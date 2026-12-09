#!/bin/sh
set -e
# Bind-mounted folders arrive owned by root; named volumes are already the agent's.
sudo chown agent:agent /workspace /memory /files 2>/dev/null || true
cd /workspace
exec /opt/sidecar/bin/uvicorn sidecar.server:create_app --factory --app-dir /opt/jammy-workspace --host 0.0.0.0 --port 9000
