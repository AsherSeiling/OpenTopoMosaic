# Reproducible OpenTopoMosaic environment: Rust release binary + GDAL + PROJ NADCON5 + Python GUI
FROM ubuntu:24.04 AS builder

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential ca-certificates curl pkg-config sqlite3 \
    && rm -rf /var/lib/apt/lists/*

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
ENV PATH="/root/.cargo/bin:${PATH}"

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release

FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl gdal-bin proj-bin proj-data python3 python3-numpy tesseract-ocr \
    && rm -rf /var/lib/apt/lists/* \
    && projsync --system-directory --file us_noaa_nadcon5_nad27_nad83_1986_conus.tif || true

WORKDIR /app
COPY --from=builder /src/target/release/histopo /app/target/release/histopo
COPY scripts ./scripts
COPY configs ./configs
COPY queries ./queries

VOLUME ["/work"]
EXPOSE 8765
ENTRYPOINT ["python3", "scripts/gui.py", "--work", "/work", "--host", "0.0.0.0", "--port", "8765"]
