# syntax=docker/dockerfile:1

FROM rust:1.99.0-bookworm AS build

WORKDIR /src

ARG VERSION=v1.1.2
ARG TARGETOS=linux
ARG TARGETARCH

COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src ./src

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin img-server \
    && cp target/release/img-server /usr/local/bin/img-server

FROM debian:bookworm-slim

ARG VERSION=v1.1.2
LABEL org.opencontainers.image.version="${VERSION}"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates passwd tzdata wget \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 1000 --create-home --shell /usr/sbin/nologin img \
    && mkdir -p /opt/work/uploads \
    && chown -R 1000:1000 /opt/work

WORKDIR /opt/work

COPY --from=build --chown=1000:1000 /usr/local/bin/img-server /opt/work/img-server

USER 1000:1000

EXPOSE 3000

CMD ["/opt/work/img-server"]
