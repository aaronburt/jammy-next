FROM node:25-bookworm-slim AS camofox-adapter
RUN npm install --prefix /opt/camofox --omit=dev @askjo/camofox-browser-mcp@1.19.0

FROM ubuntu:26.04 AS workspace-base
ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONUNBUFFERED=1 \
    PYDANTIC_AI_NO_BANNER=1 \
    WORKSPACE_DIR=/workspace \
    MEMORY_DIR=/memory
RUN apt-get update && apt-get install -y --no-install-recommends \
        sudo tini tzdata ca-certificates curl wget git jq ripgrep unzip zip 7zip less nano vim-tiny xxd file tree procps htop \
        poppler-utils pandoc ffmpeg imagemagick sqlite3 rsync openssh-client dnsutils iputils-ping iproute2 iptables \
        build-essential python3 python3-venv python3-pip \
    && rm -rf /var/lib/apt/lists/*
COPY --from=camofox-adapter /usr/local/bin/node /usr/local/bin/node
COPY --from=camofox-adapter /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx
ENV NPM_CONFIG_PREFIX=/home/agent/.npm-global \
    PATH=/opt/jammy-workspace/bin:/opt/venv/bin:/home/agent/.npm-global/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN userdel -r ubuntu \
    && useradd -m -u 1000 -s /bin/bash agent \
    && echo 'agent ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/agent && chmod 0440 /etc/sudoers.d/agent \
    && mkdir -p /workspace /memory /files && chown agent:agent /workspace /memory /files
COPY tools-requirements.txt /tmp/tools-requirements.txt
RUN python3 -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir -r /tmp/tools-requirements.txt && rm /tmp/tools-requirements.txt \
    && chown -R agent:agent /opt/venv
COPY requirements.txt /tmp/requirements.txt
RUN python3 -m venv /opt/sidecar && /opt/sidecar/bin/pip install --no-cache-dir -r /tmp/requirements.txt && rm /tmp/requirements.txt
COPY sidecar /opt/jammy-workspace/sidecar
# apt/pip wrappers that remember installs (sidecar/packages.py). apt goes in /usr/local/sbin so sudo finds it too.
COPY bin/jammy-packages /opt/jammy-workspace/bin/jammy-packages
RUN cd /opt/jammy-workspace/bin && for tool in apt apt-get pip pip3; do ln -s jammy-packages "$tool"; done \
    && ln -s /opt/jammy-workspace/bin/jammy-packages /usr/local/sbin/apt \
    && ln -s /opt/jammy-workspace/bin/jammy-packages /usr/local/sbin/apt-get
COPY entrypoint.sh /usr/local/bin/jammy-workspace
USER agent
WORKDIR /workspace
EXPOSE 9000
HEALTHCHECK --interval=30s --timeout=3s --start-period=20s CMD curl -fsS http://127.0.0.1:9000/healthz >/dev/null || exit 1
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/jammy-workspace"]

FROM workspace-base AS workspace-camofox
COPY --from=camofox-adapter /opt/camofox /opt/camofox

FROM workspace-base AS workspace
