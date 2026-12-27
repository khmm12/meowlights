# Use the tested Linux kits, not a second Rust build.
FROM scratch AS kit-amd64
ADD dist/meowlights-*-linux-x86_64.tar.gz /kit/

FROM scratch AS kit-arm64
ADD dist/meowlights-*-linux-arm64.tar.gz /kit/

FROM kit-${TARGETARCH} AS kit

# Pin the multi-platform index, not an individual architecture's manifest.
FROM docker.io/library/debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
LABEL org.opencontainers.image.source="https://github.com/khmm12/meowlights" \
      org.opencontainers.image.licenses="MIT"
WORKDIR /app
COPY --from=kit /kit/*/meowlights /usr/local/bin/meowlights
COPY LICENSE NOTICE.md ./
COPY examples/winter.meow.json examples/winter.meow.json
ENV MEOWLIGHTS_DATA_DIR=/data
USER 10001:10001
RUN --network=none ["/usr/local/bin/meowlights", "project", "examples/winter.meow.json"]
ENTRYPOINT ["/usr/local/bin/meowlights"]
CMD ["server", "run"]
