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
RUN apt-get update && apt-get install -y --no-install-recommends \
        sudo tini tzdata ca-certificates curl wget git jq ripgrep unzip zip less nano file procps poppler-utils \
        build-essential python3 python3-venv python3-pip \
    && rm -rf /var/lib/apt/lists/*
# Node.js 22 and npm, from the same image that builds the Camofox adapter (Ubuntu's own nodejs is older). Global
# `npm install -g` goes to the persistent home volume, so the agent needs no sudo for it.
COPY --from=camofox-adapter /usr/local/bin/node /usr/local/bin/node
COPY --from=camofox-adapter /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx
ENV NPM_CONFIG_PREFIX=/home/agent/.npm-global \
    PATH=/home/agent/.npm-global/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
# Ubuntu 24.04 ships a `ubuntu` user at uid 1000; replace it with `agent`.
RUN userdel -r ubuntu \
    && useradd -m -u 1000 -s /bin/bash agent \
    && echo 'agent ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/agent && chmod 0440 /etc/sudoers.d/agent \
    && mkdir -p /workspace /memory /files && chown agent:agent /workspace /memory /files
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
