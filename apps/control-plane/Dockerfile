FROM node:24-bookworm-slim AS build

WORKDIR /app

COPY apps/control-plane/package.json apps/control-plane/package-lock.json ./
RUN npm ci

COPY apps/control-plane/ ./
RUN npm run typecheck && npm run build && npm prune --omit=dev

FROM node:24-bookworm-slim AS runtime

ENV NODE_ENV=production
ENV PORT=3000
ENV CONTROL_PLANE_DB_FILE=/data/godot-relay.sqlite

RUN apt-get update \
    && apt-get install --no-install-recommends -y ca-certificates libstdc++6 \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data \
    && chown node:node /data

WORKDIR /app

COPY --from=build --chown=node:node /app/package.json /app/package-lock.json ./
COPY --from=build --chown=node:node /app/node_modules ./node_modules
COPY --from=build --chown=node:node /app/build ./build
COPY --from=build --chown=node:node /app/migrate.mjs ./migrate.mjs
COPY --from=build --chown=node:node /app/app/db/migrations ./app/db/migrations

USER node
VOLUME ["/data"]
EXPOSE 3000

CMD ["sh", "-c", "npm run auth:migrate && npm start"]
