# CAVE Unified Runtime — Multi-stage build
# Target: ~50MB final image

FROM rust:1.85-alpine AS builder

RUN apk add --no-cache musl-dev openssl-dev openssl-libs-static

WORKDIR /build
COPY . .

RUN cargo build --release --bin cave-runtime

# Runtime image
FROM alpine:3.21

RUN apk add --no-cache ca-certificates

COPY --from=builder /build/target/release/cave-runtime /usr/local/bin/cave-runtime
COPY cave-runtime.yaml /etc/cave/cave-runtime.yaml

EXPOSE 8080 9090

# In a container 127.0.0.1 is the container alone, and a published port ends in
# nothing. Who else reaches the server is then up to the port that is
# published: `-p 127.0.0.1:8080:8080` is for this computer only. It is set here
# and not in the command, so that it stays when somebody gives another command,
# and `-e CAVE_BIND=127.0.0.1` counts, for one that only its pod may reach.
ENV CAVE_BIND=0.0.0.0

ENTRYPOINT ["cave-runtime"]
CMD ["--config", "/etc/cave/cave-runtime.yaml"]
