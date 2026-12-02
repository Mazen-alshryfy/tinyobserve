ARG BINARY=builder

FROM rust:1.95.0-alpine@sha256:606fd313a0f49743ee2a7bd49a0914bab7deedb12791f3a846a34a4711db7ed2 AS builder
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build -p tinyobserve --release --locked \
 && cp target/release/tinyobserve /tinyobserve

# CI builds the binaries first and drops them in prebuilt/<arch>/.
FROM scratch AS prebuilt
ARG TARGETARCH
COPY prebuilt/${TARGETARCH}/tinyobserve /tinyobserve

FROM ${BINARY} AS binary

FROM scratch
COPY --from=binary --chmod=0755 /tinyobserve /usr/bin/tinyobserve
LABEL org.opencontainers.image.source=https://github.com/jdrouet/tinyobserve
USER 10001:10001
WORKDIR /var/lib/tinyobserve
EXPOSE 4318 8080
ENTRYPOINT ["/usr/bin/tinyobserve"]
CMD ["--config", "/etc/tinyobserve/config.toml"]
