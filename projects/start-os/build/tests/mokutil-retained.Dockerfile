FROM debian:trixie-slim AS build
ENV DEBIAN_FRONTEND=noninteractive
COPY target/mokutil-source/startos-source.tar.gz /input/source.tar.gz
RUN mkdir -p /build/source && tar -xzf /input/source.tar.gz -C /build/source \
    && apt-get update \
    && apt-get install --no-install-recommends -y mokutil dpkg-dev quilt \
    && cp /usr/bin/mokutil /unpatched-mokutil
WORKDIR /build/source
RUN apt-get build-dep --no-install-recommends -y . \
    && test "$(dpkg-parsechangelog --offset 1 --count 1 -SVersion)" = "$(dpkg-query -W -f='${source:Version}' mokutil)" \
    && quilt --quiltrc /dev/null pop -a \
    && quilt --quiltrc /dev/null delete startos-shared-auth.patch
COPY projects/start-os/build/tests/mokutil-file-fixture.c projects/start-os/build/tests/mokutil-file-fixture-build /fixture/
RUN bash /fixture/mokutil-file-fixture-build /fixture/mokutil-file-fixture.c /mokutil-file-fixture.so
COPY projects/start-os/build/image-recipe/with-debian-source /recipe/with-debian-source
COPY projects/start-os/build/image-recipe/mokutil /recipe/mokutil
RUN /recipe/mokutil/build /recipe/mokutil \
    "$(dpkg-query -W -f='${source:Version}' mokutil)" "$(cat /recipe/mokutil/revision)" \
    /usr/share/doc/mokutil/startos-source.tar.gz

FROM debian:trixie-slim
ENV DEBIAN_FRONTEND=noninteractive MOKUTIL_EFIVAR_FIXTURE=/mokutil-file-fixture.so
COPY --from=build /mokutil-file-fixture.so /mokutil-file-fixture.so
RUN apt-get update && apt-get install --no-install-recommends -y mokutil nodejs openssl \
    && dpkg-query -W -f='${binary:Package}\n' > /packages.before \
    && cp -a /etc/apt/sources.list.d /apt-sources.before
COPY --from=build /build/mokutil_*.deb /build/startos-source.tar.gz /tmp/native/
COPY --from=build /unpatched-mokutil /unpatched-mokutil
RUN dpkg -i /tmp/native/mokutil_*.deb \
    && install -m 644 /tmp/native/startos-source.tar.gz /usr/share/doc/mokutil/startos-source.tar.gz \
    && rm -rf /tmp/native
COPY projects/start-os/build/image-recipe/mokutil /mokutil-source
COPY projects/start-os/build/image-recipe/mokutil/revision /mokutil-revision
COPY projects/start-os/build/tests/mokutil-*.mjs /
ENTRYPOINT ["node"]
