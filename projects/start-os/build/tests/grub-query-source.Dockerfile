FROM debian:trixie-slim AS source
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install --no-install-recommends -y grub-common
COPY projects/start-os/build/image-recipe/with-debian-source /with-debian-source
RUN version=$(dpkg-query -W -f='${source:Version}' grub-common) \
    && /with-debian-source grub2 "$version" sh -c 'tar -czf /grub-query-source.tar.gz .'

FROM scratch
COPY --from=source /grub-query-source.tar.gz /grub-query-source.tar.gz
