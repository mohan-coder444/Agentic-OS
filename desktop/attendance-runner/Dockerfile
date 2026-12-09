FROM node:22.21.0-bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive \
    PLAYWRIGHT_BROWSERS_PATH=/ms-playwright

WORKDIR /runner
COPY package.json ./
RUN npm install --no-audit --no-fund \
 && node node_modules/playwright/cli.js install --with-deps chromium \
 && rm -rf /var/lib/apt/lists/*

COPY entry.mjs ./
COPY attendance.mjs ./

USER 1000:1000
ENTRYPOINT ["node", "/runner/entry.mjs"]
