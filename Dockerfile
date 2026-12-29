# The node, and scripts/fetch-models.sh with what it needs. docker-compose.yml uses it for both.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl jq \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home jett
COPY --from=build /src/target/release/jett-node /usr/local/bin/
COPY models.json /jett/
COPY scripts/fetch-models.sh /jett/scripts/
USER jett
CMD ["jett-node"]
