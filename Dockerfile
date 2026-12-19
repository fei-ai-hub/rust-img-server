# syntax=docker/dockerfile:1

# 构建阶段固定在构建机平台（CI 为 linux/amd64）：amd64 原生编译，arm64 用交叉工具链原生编译，
# 避免在 QEMU 模拟下运行 rustc（这是多架构构建耗时 ~10 分钟的主要原因）。
FROM --platform=$BUILDPLATFORM rust:1.99.0-bookworm AS build

WORKDIR /src

ARG VERSION=v1.10.0
ARG BUILDARCH
ARG TARGETARCH
ARG TARGETOS=linux

COPY rust-toolchain.toml ./

RUN set -eux; \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then \
        case "$TARGETARCH" in \
            arm64) \
                apt-get update; \
                apt-get install -y --no-install-recommends \
                    gcc-aarch64-linux-gnu libc6-dev-arm64-cross; \
                rm -rf /var/lib/apt/lists/*; \
                rustup target add aarch64-unknown-linux-gnu; \
                ;; \
            *) \
                echo "unsupported cross build: $BUILDARCH -> $TARGETARCH" >&2; \
                exit 1; \
                ;; \
        esac; \
    fi

COPY Cargo.toml Cargo.lock ./

# 先只编译依赖，配合 buildx GHA 缓存复用工具链与依赖产物；Cargo.lock 变化时才重新编译依赖层。
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    set -eux; \
    mkdir -p src; \
    printf 'fn main() {}\n' > src/main.rs; \
    if [ "$BUILDARCH" = "$TARGETARCH" ]; then \
        cargo build --release --locked --bin img-server; \
    else \
        CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
            AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
            CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
            cargo build --release --locked --target aarch64-unknown-linux-gnu --bin img-server; \
    fi

COPY src ./src
COPY web ./web

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    set -eux; \
    find src -type f -exec touch {} +; \
    if [ "$BUILDARCH" = "$TARGETARCH" ]; then \
        cargo build --release --locked --bin img-server; \
        cp target/release/img-server /out-img-server; \
    else \
        CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
            AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
            CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
            cargo build --release --locked --target aarch64-unknown-linux-gnu --bin img-server; \
        cp target/aarch64-unknown-linux-gnu/release/img-server /out-img-server; \
    fi

FROM debian:bookworm-slim

ARG VERSION=v1.10.0
LABEL org.opencontainers.image.version="${VERSION}"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates passwd tzdata wget \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 1000 --create-home --shell /usr/sbin/nologin img \
    && mkdir -p /opt/work/uploads \
    && chown -R 1000:1000 /opt/work

WORKDIR /opt/work

COPY --from=build --chown=1000:1000 /out-img-server /opt/work/img-server

USER 1000:1000

EXPOSE 3000

CMD ["/opt/work/img-server"]
