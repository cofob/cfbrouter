FROM debian:trixie-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 /var/lib/cfbrouter
ENV HOME=/var/lib/cfbrouter
WORKDIR /var/lib/cfbrouter
USER 10001:10001

FROM runtime AS agent
COPY --chmod=755 cfbrouter-agent /usr/local/bin/
ENTRYPOINT ["cfbrouter-agent", "--config", "/etc/cfbrouter/agent.toml"]
CMD ["run", "--headless", "--non-interactive"]

FROM runtime AS backend
COPY --chmod=755 cfbrouter /usr/local/bin/
EXPOSE 8080
ENTRYPOINT ["cfbrouter"]
CMD ["serve"]
