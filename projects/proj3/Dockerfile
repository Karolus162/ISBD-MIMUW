FROM rust:1-bookworm AS builder
WORKDIR /build

COPY proj2/Cargo.toml proj2/Cargo.lock proj2/
COPY proj2/src proj2/src
COPY proj3/Cargo.toml proj3/Cargo.lock proj3/
COPY proj3/src proj3/src

WORKDIR /build/proj3
RUN cargo build --release --locked

FROM debian:bookworm-slim
COPY --from=builder /build/proj3/target/release/proj3 /usr/local/bin/proj3

ENV DB_DATA_DIR=/db
VOLUME ["/db", "/data"]
EXPOSE 1620

CMD ["proj3"]