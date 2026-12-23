# CAVE Unified Runtime — Multi-stage build
# Target: ~50MB final image

FROM rust:1.85-alpine AS builder

RUN apk add --no-cache musl-dev openssl-dev openssl-libs-static

WORKDIR /build
COPY . .

RUN cargo build --release --bin cave-runtime

# Runtime image
FROM alpine:3.21

# The program runs as a user of its own. The user's home is the data folder,
# the only place it may write to. The number is fixed: a folder of the host that
# is mounted there has to belong to 10001, and Kubernetes can tell from a number
# that the user is not root (runAsNonRoot).
RUN apk add --no-cache ca-certificates \
    && addgroup -S -g 10001 cave \
    && adduser -S -D -u 10001 -G cave -h /var/lib/cave cave

COPY --from=builder /build/target/release/cave-runtime /usr/local/bin/cave-runtime
COPY cave-runtime.yaml /etc/cave/cave-runtime.yaml

# Where `cave-runtime cluster init` puts a cluster unless told otherwise, and
# where the server looks for one.
ENV CAVE_DATA_DIR=/var/lib/cave
WORKDIR /var/lib/cave
USER 10001:10001

# 8080, and 2379 and 6443 with a cluster: none of them needs root, as they are
# above 1023.
EXPOSE 8080 9090

# In a container 127.0.0.1 is the container alone, and a published port ends in
# nothing. Who else reaches the server is then up to the port that is
# published: `-p 127.0.0.1:8080:8080` is for this computer only. It is set here
# and not in the command, so that it stays when somebody gives another command,
# and `-e CAVE_BIND=127.0.0.1` counts, for one that only its pod may reach.
ENV CAVE_BIND=0.0.0.0

# /health answers without a token. It is asked on the default port; a container
# that is started with another --port needs a check of its own.
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s \
    CMD ["wget", "-q", "-O", "/dev/null", "http://127.0.0.1:8080/health"]

ENTRYPOINT ["cave-runtime"]
CMD ["--config", "/etc/cave/cave-runtime.yaml"]
