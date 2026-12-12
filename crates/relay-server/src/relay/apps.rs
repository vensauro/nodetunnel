use std::collections::HashMap;
use crate::relay::rooms::Rooms;
use crate::relay::usage::Usage;

pub struct App {
    pub id: u64,
    pub token: String,
    pub rooms: Rooms,
    /// Not yet reported.
    pub usage: Usage,
}

impl App {
    pub fn new(id: u64, token: String) -> Self {
        Self {
            id,
            token,
            rooms: Rooms::new(),
            usage: Usage::default(),
        }
    }
}

#[derive(Default)]
pub struct Apps {
    by_id: HashMap<u64, App>,
    token_to_id: HashMap<String, u64>,
    next_id: u64,
    /// Usage of clients whose app is unknown.
    unattributed: Usage,
}

impl Apps {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create(&mut self, token: String) -> u64 {
        let app_id = self.next_id;
        self.next_id += 1;

        let app = App::new(app_id, token.clone());
        self.by_id.insert(app_id, app);
        self.token_to_id.insert(token, app_id);

        app_id
    }
    
    pub fn iter(&self) -> impl Iterator<Item = &App> {
        self.by_id.values()
    }

    pub fn get(&self, id: u64) -> Option<&App> {
        self.by_id.get(&id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut App> {
        self.by_id.get_mut(&id)
    }

    pub fn get_or_create(&mut self, token: &str) -> u64 {
        match self.token_to_id.get(token) {
            Some(id) => *id,
            None => self.create(token.to_string()),
        }
    }

    /// The counters for `token`, or the shared ones for an app this relay hasn't
    /// seen a valid login for: made-up app IDs must not grow the map.
    pub fn usage_mut(&mut self, token: &str) -> &mut Usage {
        match self.token_to_id.get(token).and_then(|id| self.by_id.get_mut(id)) {
            Some(app) => &mut app.usage,
            None => &mut self.unattributed,
        }
    }

    /// Every set of counters with its app ID (empty for unattributed).
    pub fn usages_mut(&mut self) -> impl Iterator<Item = (&str, &mut Usage)> {
        std::iter::once(("", &mut self.unattributed))
            .chain(self.by_id.values_mut().map(|app| (app.token.as_str(), &mut app.usage)))
    }
}
