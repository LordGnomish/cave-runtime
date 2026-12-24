# CAVE Unified Runtime — the server as an image, for amd64 and arm64.
#
#   docker build -t cave-runtime .
#
# scripts/image_smoke.sh tries it, and .github/workflows/image.yml does both.
#
# The Rust here is a current stable one, which the crates in Cargo.lock need.
# `rust-version` in Cargo.toml is another thing: what our own code may use.

FROM rust:1.100-alpine AS base
# protoc for etcd-client; the rest for OpenSSL, which is linked into the program.
RUN apk add --no-cache mimalloc2 musl-dev openssl-dev openssl-libs-static pkgconf protobuf-dev protoc
WORKDIR /build

# The workspace without its code. It is the same after a change in the code, and
# then the next stage is kept as well.
FROM base AS skeleton
COPY . .
RUN sh scripts/image_skeleton.sh . /skeleton

FROM base AS builder
# The threads of the compiler wait for each other in the malloc of musl. This one
# is for the build alone: the program does not contain it.
ENV LD_PRELOAD=/usr/lib/libmimalloc.so.2
COPY --from=skeleton /skeleton ./
RUN cargo build --release --locked -p cave-runtime --bin cave-runtime
COPY . .
# cargo goes by the time of a file, and the ones that came just now are older
# than what the line above has built in their place. `target` goes, so that the
# layer is the program alone.
RUN find crates tools -name '*.rs' -exec touch {} + \
    && cargo build --release --locked -p cave-runtime --bin cave-runtime \
    && mv target/release/cave-runtime /cave-runtime \
    && rm -rf target

# Runtime image
FROM alpine:3.25

# The program runs as a user of its own. The user's home is the data folder,
# the only place it may write to. The number is fixed: a folder of the host that
# is mounted there has to belong to 10001, and Kubernetes can tell from a number
# that the user is not root (runAsNonRoot).
RUN apk add --no-cache ca-certificates \
    && addgroup -S -g 10001 cave \
    && adduser -S -D -u 10001 -G cave -h /var/lib/cave cave

COPY --from=builder /cave-runtime /usr/local/bin/cave-runtime
COPY cave-runtime.yaml /etc/cave/cave-runtime.yaml
COPY LICENSE NOTICE /usr/share/licenses/cave-runtime/
COPY LICENSES /usr/share/licenses/cave-runtime/LICENSES/

# Where `cave-runtime cluster init` puts a cluster unless told otherwise, and
# where the server looks for one.
ENV CAVE_DATA_DIR=/var/lib/cave
WORKDIR /var/lib/cave
USER 10001:10001

# 8080, and 2379 and 6443 with a cluster: none of them needs root, as they are
# above 1023.
EXPOSE 8080

# In a container 127.0.0.1 is the container alone, and a published port ends in
# nothing. Who else reaches the server is then up to the port that is
# published: `-p 127.0.0.1:8080:8080` is for this computer only. It is set here
# and not in the command, so that it stays when somebody gives another command,
# and `-e CAVE_BIND=127.0.0.1` counts, for one that only its pod may reach.
ENV CAVE_BIND=0.0.0.0

# /health answers without a token. It is asked on the default port; a container
# that is started with another --port needs a check of its own. `-Y off`: not
# through the proxy that Docker may give a container.
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s \
    CMD ["wget", "-Y", "off", "-q", "-O", "/dev/null", "http://127.0.0.1:8080/health"]

ENTRYPOINT ["cave-runtime"]
CMD ["--config", "/etc/cave/cave-runtime.yaml"]
