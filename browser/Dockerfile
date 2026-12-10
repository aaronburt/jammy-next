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
EXPOSE 9377
CMD ["node", "server.js"]
