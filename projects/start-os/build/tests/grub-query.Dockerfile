FROM debian:trixie-slim AS builder
ENV DEBIAN_FRONTEND=noninteractive
ARG GRUB_SOURCE_SHA256
COPY target/grub-query-source/grub-query-source.tar.gz /grub-query-source.tar.gz
RUN echo "$GRUB_SOURCE_SHA256  /grub-query-source.tar.gz" | sha256sum -c - \
    && mkdir /grub-source \
    && tar -xzf /grub-query-source.tar.gz -C /grub-source \
    && apt-get update \
    && apt-get build-dep --no-install-recommends -y /grub-source \
    && apt-get install --no-install-recommends -y nodejs grub-common gnupg
COPY projects/start-os/build/image-recipe/grub-query /grub-query
RUN mkdir /output /disk-output && chown 65534:65534 /disk-output && chmod 0700 /disk-output \
    && cd /grub-source && /grub-query/build /output
COPY projects/start-os/build/tests/grub-hostfs-read-test.c projects/start-os/build/tests/grub-hostfs-read-test.mk /
RUN make -C /grub-source/startos-query-build/grub-core -f Makefile -f /grub-hostfs-read-test.mk grub-hostfs-read-test
COPY projects/start-os/build/tests/grub-query-test.mjs /grub-query-test.mjs
COPY projects/start-os/debian/postinst /startos-postinst

FROM scratch AS export
COPY --from=builder /output/ /
