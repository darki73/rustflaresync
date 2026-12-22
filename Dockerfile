FROM rust:1.95-alpine AS build
RUN apk add --no-cache musl-dev cmake make perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked && cp target/release/rustflaresync /rustflaresync

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /rustflaresync /rustflaresync
USER 65532:65532
EXPOSE 9090
ENTRYPOINT ["/rustflaresync"]
CMD ["--config", "/etc/rustflaresync/config.toml"]
