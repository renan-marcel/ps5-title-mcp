# syntax=docker/dockerfile:1
FROM rust:1.91-slim-trixie AS builder

RUN rustup target add x86_64-unknown-freebsd && \
    rustup component add clippy && \
    apt-get update && \
    apt-get install -y --no-install-recommends \
        ca-certificates git clang-19 llvm-19 lld-19 make unzip wget \
        python3 python3-venv python3-pip && \
    rm -rf /var/lib/apt/lists/*

ENV PATH="/opt/sdk/bin:/usr/lib/llvm-19/bin:${PATH}"

WORKDIR /src

COPY docker/sdk.ref /tmp/sdk.ref
COPY .cache/sdk.tar /tmp/sdk.tar
RUN set -eu; \
    SDK_REF="$(tr -d '\r\n' < /tmp/sdk.ref)"; \
    mkdir -p /tree; \
    tar -xf /tmp/sdk.tar -C /tree; \
    sed -i 's/\r$//' /tree/platform/tools/setup-sdk.sh /tree/host/bin/prospero-clang /tree/host/bin/prospero-clang++; \
    bash /tree/platform/tools/setup-sdk.sh /opt/sdk "$SDK_REF" /tmp/sdk-cache; \
    rm -rf /tmp/sdk.tar /tmp/sdk-cache

RUN git clone https://github.com/renan-marcel/ps5-mcp-core.git /tmp/ps5-mcp-core && \
    git -C /tmp/ps5-mcp-core checkout f32d72c6ebf0404e5d3d7cbcafe24a5297d14ea1

COPY Cargo.toml ./
COPY crates/ ./crates/
COPY payload/ ./payload/
COPY tests/ ./tests/

RUN mkdir -p /src/payload/core && \
    cp -R /tmp/ps5-mcp-core/. /src/payload/core/ && \
    mkdir -p /src/payload/core/sdk && \
    cp -R /tree/rust/ps5-platform /tree/rust/ps5-sys /src/payload/core/sdk/

# 1. Host unit tests, production C scanner test, and clippy
RUN cargo test --workspace && \
    cargo clippy --workspace --all-targets -- -D warnings && \
    clang-19 -std=gnu11 -Wall -Wextra -Werror -O2 \
        /src/payload/c_shim/title_shim.c /src/tests/test_title_scanner.c \
        -o /tmp/test_title_scanner && \
    /tmp/test_title_scanner

# 2. Cross-compile no_std Rust PS5 payload ps5-titled.elf
RUN set -eu; \
    mkdir -p /out; \
    prospero-clang -std=gnu11 -Wall -Wextra -Werror -O2 \
        -c /src/payload/core/c_shim/ps5_mcp_shim.c -o /tmp/ps5_mcp_shim.o; \
    prospero-clang -std=gnu11 -Wall -Wextra -Werror -O2 \
        -c /src/payload/c_shim/title_shim.c -o /tmp/title_shim.o; \
    RUSTFLAGS="-D warnings -C relocation-model=pic -C force-unwind-tables=yes" \
        cargo build --manifest-path /src/payload/Cargo.toml \
            --release --target x86_64-unknown-freebsd; \
    prospero-clang -Wl,-u,main \
        /src/payload/target/x86_64-unknown-freebsd/release/libps5_titled.a \
        /tmp/ps5_mcp_shim.o \
        /tmp/title_shim.o \
        -lps5platform -lkernel_sys \
        -o /out/ps5-titled.elf; \
    llvm-readelf -l /out/ps5-titled.elf | grep LOAD

# 3. Official MCP Python SDK E2E test
RUN set -eu; \
    python3 -m venv /opt/venv; \
    /opt/venv/bin/pip install --no-cache-dir "mcp>=2.4,<3" httpx pytest pytest-asyncio; \
    /opt/venv/bin/pytest -v /src/tests/test_title_mcp_e2e.py

FROM scratch AS out
COPY --from=builder /out/ps5-titled.elf /ps5-titled.elf
