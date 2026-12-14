//! Streaming mono resampler: push any number of samples in, get whatever
//! is ready out. Used to convert between Godot's mix rate and Opus's 48 kHz.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Async, FixedAsync, Resampler as _, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};

/// Input frames per resampler call. 5 ms at 48 kHz keeps the added latency small.
const CHUNK: usize = 240;

/// Converts a mono stream from one sample rate to another. Rates that are
/// equal pass straight through with no delay.
pub struct StreamResampler {
    inner: Option<Async<f32>>,
    from: u32,
    to: u32,
    pending: Vec<f32>,
    out: Vec<f32>,
}

impl StreamResampler {
    pub fn new(from: u32, to: u32) -> Self {
        assert!(from > 0 && to > 0, "sample rates must be positive");
        let inner = (from != to).then(|| {
            // A short sinc keeps the delay about 1 ms while still filtering
            // aliasing when going down, e.g. 48 kHz to 22.05 kHz.
            let params = SincInterpolationParameters::new(64, WindowFunction::BlackmanHarris2)
                .oversampling_factor(128)
                .interpolation(SincInterpolationType::Linear);
            Async::<f32>::new_sinc(to as f64 / from as f64, 1.1, &params, CHUNK, 1, FixedAsync::Input)
                .expect("valid resampler parameters")
        });
        let out_len = inner.as_ref().map_or(0, |r| r.output_frames_max());
        Self { inner, from, to, pending: Vec::with_capacity(CHUNK * 2), out: vec![0.0; out_len] }
    }

    pub fn input_rate(&self) -> u32 {
        self.from
    }

    pub fn output_rate(&self) -> u32 {
        self.to
    }

    /// Delay the resampler adds, in output frames.
    pub fn delay_frames(&self) -> usize {
        self.inner.as_ref().map_or(0, |r| r.output_delay())
    }

    /// Input samples held back until a full chunk arrives.
    pub fn pending_frames(&self) -> usize {
        self.pending.len()
    }

    /// Resamples `input` and appends the frames that are ready to `output`.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        let Some(resampler) = self.inner.as_mut() else {
            output.extend_from_slice(input);
            return;
        };
        self.pending.extend_from_slice(input);
        let mut used = 0;
        loop {
            let need = resampler.input_frames_next();
            if self.pending.len() - used < need {
                break;
            }
            let chunk = &self.pending[used..used + need];
            let in_buf = InterleavedSlice::new(chunk, 1, need).expect("chunk fits");
            let out_frames = self.out.len();
            let mut out_buf =
                InterleavedSlice::new_mut(&mut self.out, 1, out_frames).expect("buffer fits");
            let (read, written) = resampler
                .process_into_buffer(&in_buf, &mut out_buf, None)
                .expect("buffers are sized by the resampler");
            output.extend_from_slice(&self.out[..written]);
            used += read;
        }
        self.pending.drain(..used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_rate_passes_through() {
        let mut r = StreamResampler::new(48_000, 48_000);
        let mut out = Vec::new();
        r.process(&[0.1, 0.2, 0.3], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
        assert_eq!(r.delay_frames(), 0);
    }

    #[test]
    fn keeps_the_rate_ratio_with_odd_sized_pushes() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (48_000, 22_050), (32_000, 48_000)] {
            let mut r = StreamResampler::new(from, to);
            let mut out = Vec::new();
            let input = vec![0.0f32; from as usize]; // one second
            for piece in input.chunks(737) {
                r.process(piece, &mut out);
            }
            let expected = to as usize;
            // Up to one chunk can still be waiting in `pending`.
            let slack = CHUNK * to as usize / from as usize + 2;
            assert!(
                out.len() <= expected && out.len() + slack >= expected,
                "{from}->{to}: {} frames, expected about {expected}",
                out.len()
            );
        }
    }
}
