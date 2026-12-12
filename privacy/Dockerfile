# The privacy shield's detector: OpenAI's Privacy Filter on CPU behind privacy/server.py. See docs/privacy-shield.md.
FROM python:3.12-slim
ENV PYTHONUNBUFFERED=1 \
    HOME=/home/privacy \
    OPF_CHECKPOINT=/home/privacy/.opf/privacy_filter \
    HF_HUB_DISABLE_TELEMETRY=1
# CPU-only PyTorch (the default wheel pulls in CUDA, several GB), then OpenAI's `opf` package at a fixed commit.
ARG OPF_COMMIT=f7f00ca7fb869683eb732c010299d901457f19c3
RUN pip install --no-cache-dir --index-url https://download.pytorch.org/whl/cpu "torch>=2.8,<3" \
    && pip install --no-cache-dir "opf @ https://github.com/openai/privacy-filter/archive/${OPF_COMMIT}.tar.gz" \
        "starlette>=1.10.0,<2" "uvicorn>=0.55.0,<1" \
    && useradd -m -u 1000 privacy && mkdir -p /home/privacy/.opf && chown -R privacy:privacy /home/privacy
COPY server.py /opt/jammy-privacy/server.py
USER privacy
WORKDIR /opt/jammy-privacy
EXPOSE 8000
CMD ["uvicorn", "server:app", "--host", "0.0.0.0", "--port", "8000", "--no-access-log"]
