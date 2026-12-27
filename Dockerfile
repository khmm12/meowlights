# Runtime image. Use the same Linux x86_64 binary as the release archive.
FROM docker.io/library/debian:trixie-slim@sha256:110eb7328fd5fe79e6ffe98b9049db1d444f645f6978f5b3575aefdf998d4dea
LABEL org.opencontainers.image.source="https://github.com/khmm12/meowlights" \
      org.opencontainers.image.licenses="MIT"
WORKDIR /app
ARG BINARY_DIR=target/release
COPY ${BINARY_DIR}/meowlights /usr/local/bin/meowlights
COPY LICENSE NOTICE.md ./
COPY examples/winter.meow.json examples/winter.meow.json
ENV MEOWLIGHTS_DATA_DIR=/data
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/meowlights"]
CMD ["server", "run"]
