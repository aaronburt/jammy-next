#!/bin/sh
set -e
sudo chown agent:agent /workspace /memory /files 2>/dev/null || true
# Reinstall apt and pip packages the agent installed before the container was recreated (sidecar/packages.py).
if [ -s /home/agent/.jammy/apt-packages.txt ] || [ -s /home/agent/.jammy/pip-packages.txt ]; then
    /usr/bin/python3 -I /opt/jammy-workspace/sidecar/packages.py restore || true
fi
cd /workspace
exec /opt/sidecar/bin/uvicorn sidecar.server:create_app --factory --app-dir /opt/jammy-workspace --host 0.0.0.0 --port 9000
