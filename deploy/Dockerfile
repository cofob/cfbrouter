FROM node:24-trixie-slim AS web
WORKDIR /app
COPY web/admin/package*.json ./
RUN npm ci --ignore-scripts
COPY web/admin/ ./
RUN npm run build

FROM rust:slim-trixie AS source
RUN rustup update stable --no-self-update && rustup default stable
WORKDIR /source
RUN apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/

FROM source AS agent-build
RUN cargo build --release --locked -p cfbrouter-agent

FROM source AS backend-build
COPY --from=web /app/dist web/admin/dist
RUN cargo build --release --locked -p cfbrouter

# Build packages against the Debian 13 glibc, even on a newer host.
FROM rust:slim-trixie AS desktop-build
RUN rustup update stable --no-self-update && rustup default stable
WORKDIR /source/desktop
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential pkg-config git libasound2-dev libfontconfig-dev libwayland-dev \
    libx11-xcb-dev libxcb-randr0-dev libxcb-xfixes0-dev libxkbcommon-dev libxkbcommon-x11-dev
COPY desktop/ ./
RUN cargo build --locked --release -j 8

FROM debian:trixie-slim AS packaging
WORKDIR /source
RUN apt-get update && apt-get install -y --no-install-recommends rpm dpkg-dev
COPY --from=agent-build /source/target/release/cfbrouter-agent target/release/
COPY --from=backend-build /source/target/release/cfbrouter target/release/
COPY --from=desktop-build /source/desktop/target/release/cfbrouter-desktop desktop/target/release/
COPY Cargo.toml ./
COPY crates/agent/config.example.toml crates/agent/
COPY deploy/config.example.toml deploy/
COPY deploy/local.example.toml deploy/
COPY packaging/ packaging/
RUN bash packaging/build-deb.sh --with-backend --with-desktop \
    && bash packaging/build-rpm.sh --with-backend --with-desktop \
    && bash packaging/test-linux-packages.sh

FROM scratch AS packages
COPY --from=packaging /source/dist/ /

FROM debian:trixie-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 /var/lib/cfbrouter
ENV HOME=/var/lib/cfbrouter
WORKDIR /var/lib/cfbrouter
USER 10001:10001

FROM runtime AS agent
COPY --from=agent-build /source/target/release/cfbrouter-agent /usr/local/bin/
ENTRYPOINT ["cfbrouter-agent", "--config", "/etc/cfbrouter/agent.toml"]
CMD ["run", "--headless", "--non-interactive"]

FROM runtime AS backend
COPY --from=backend-build /source/target/release/cfbrouter /usr/local/bin/
EXPOSE 8080
ENTRYPOINT ["cfbrouter"]
CMD ["serve"]
