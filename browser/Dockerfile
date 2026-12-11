FROM node:25-trixie-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates unzip build-essential python3 \
    libgtk-3-0 libdbus-glib-1-2 libxt6 libasound2t64 libx11-xcb1 libxcomposite1 \
    libxcursor1 libxdamage1 libxfixes3 libxi6 libxrandr2 libxrender1 libxss1 libxtst6 \
    libegl1 libgl1-mesa-dri libgbm1 fonts-liberation fonts-noto-color-emoji fontconfig \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o node -g node /opt/camofox

USER node
RUN npm install --prefix /opt/camofox --omit=dev @askjo/camofox-browser@1.19.0 playwright-core@1.64.1
WORKDIR /opt/camofox/node_modules/@askjo/camofox-browser
COPY camofox.config.json ./camofox.config.json
COPY plugins/jammy ./plugins/jammy
COPY watchdog.mjs /opt/camofox/watchdog.mjs
EXPOSE 9377
# For `docker ps` and anything watching Docker's health status. The restart itself is watchdog.mjs's job.
HEALTHCHECK --interval=30s --timeout=10s --start-period=90s --retries=3 \
    CMD ["node", "-e", "fetch('http://127.0.0.1:9377/health',{signal:AbortSignal.timeout(8000)}).then(r=>process.exit(r.ok?0:1),()=>process.exit(1))"]
CMD ["node", "/opt/camofox/watchdog.mjs"]
