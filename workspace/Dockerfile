# The workspace: a long-lived Ubuntu box where the agent works. It runs the agent sidecar (Pydantic AI) and the shell
# the agent uses. `agent` has passwordless sudo so any tool can be installed. There is no Docker socket in here.
FROM node:22-bookworm-slim AS camofox-adapter
RUN npm install --prefix /opt/camofox --omit=dev @askjo/camofox-browser-mcp@1.19.0

FROM ubuntu:24.04 AS workspace-base
ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONUNBUFFERED=1 \
    PYDANTIC_AI_NO_BANNER=1 \
    WORKSPACE_DIR=/workspace \
    MEMORY_DIR=/memory
# The agent's everyday toolkit, so it rarely has to install anything: archives (zip, 7z), media (ffmpeg, ImageMagick),
# documents (pandoc, poppler-utils), data (sqlite3, jq), network (curl, wget, ssh, dig, ping, rsync) and editors (nano, vi).
RUN apt-get update && apt-get install -y --no-install-recommends \
        sudo tini tzdata ca-certificates curl wget git jq ripgrep unzip zip 7zip less nano vim-tiny file tree procps htop \
        poppler-utils pandoc ffmpeg imagemagick sqlite3 rsync openssh-client dnsutils iputils-ping \
        build-essential python3 python3-venv python3-pip \
    && rm -rf /var/lib/apt/lists/*
# Node.js 22 and npm, from the same image that builds the Camofox adapter (Ubuntu's own nodejs is older). Global
# `npm install -g` goes to the persistent home volume, so the agent needs no sudo for it.
COPY --from=camofox-adapter /usr/local/bin/node /usr/local/bin/node
COPY --from=camofox-adapter /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx
ENV NPM_CONFIG_PREFIX=/home/agent/.npm-global \
    PATH=/opt/venv/bin:/home/agent/.npm-global/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
# Ubuntu 24.04 ships a `ubuntu` user at uid 1000; replace it with `agent`.
RUN userdel -r ubuntu \
    && useradd -m -u 1000 -s /bin/bash agent \
    && echo 'agent ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/agent && chmod 0440 /etc/sudoers.d/agent \
    && mkdir -p /workspace /memory /files && chown agent:agent /workspace /memory /files
# A general-purpose Python environment for the agent, first on PATH, so `python3` and `pip install` just work (Ubuntu's own
# Python refuses pip installs). It is separate from the sidecar's venv below. Installs land here and last until the
# container is recreated; `pip install --user` is not available inside a venv.
COPY tools-requirements.txt /tmp/tools-requirements.txt
RUN python3 -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir -r /tmp/tools-requirements.txt && rm /tmp/tools-requirements.txt \
    && chown -R agent:agent /opt/venv
COPY requirements.txt /tmp/requirements.txt
RUN python3 -m venv /opt/sidecar && /opt/sidecar/bin/pip install --no-cache-dir -r /tmp/requirements.txt && rm /tmp/requirements.txt
COPY sidecar /opt/jammy-workspace/sidecar
COPY entrypoint.sh /usr/local/bin/jammy-workspace
USER agent
WORKDIR /workspace
EXPOSE 9000
HEALTHCHECK --interval=30s --timeout=3s --start-period=20s CMD curl -fsS http://127.0.0.1:9000/healthz >/dev/null || exit 1
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/jammy-workspace"]

FROM workspace-base AS workspace-camofox
USER root
COPY --from=camofox-adapter /opt/camofox /opt/camofox
RUN /opt/sidecar/bin/pip install --no-cache-dir 'pydantic-ai-slim[openai,mcp]>=2,<3'
USER agent

FROM workspace-base AS workspace
