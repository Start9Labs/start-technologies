FROM debian:trixie-slim AS file-fixture
RUN apt-get update && apt-get install --no-install-recommends -y gcc libc6-dev dpkg-dev
COPY projects/start-os/build/tests/mokutil-file-fixture.c projects/start-os/build/tests/mokutil-file-fixture-build /fixture/
RUN bash /fixture/mokutil-file-fixture-build /fixture/mokutil-file-fixture.c /mokutil-file-fixture.so

FROM debian:trixie-slim
ENV DEBIAN_FRONTEND=noninteractive MOKUTIL_EFIVAR_FIXTURE=/mokutil-file-fixture.so
COPY --from=file-fixture /mokutil-file-fixture.so /mokutil-file-fixture.so
RUN apt-get update && apt-get install --no-install-recommends -y mokutil nodejs openssl \
    && cp /usr/bin/mokutil /unpatched-mokutil \
    && mkdir /binary-only \
    && touch /binary-only/Packages \
    && printf 'deb [trusted=yes] file:/binary-only ./\n' > /etc/apt/sources.list.d/binary-only.list \
    && dpkg-query -W -f='${binary:Package}\n' > /packages.before \
    && cp -a /etc/apt/sources.list.d /apt-sources.before
COPY projects/start-os/build/image-recipe/with-debian-source /with-debian-source
COPY projects/start-os/build/image-recipe/mokutil /mokutil-source
COPY projects/start-os/build/tests/mokutil-install-test.sh /mokutil-install-test.sh
RUN /mokutil-install-test.sh /mokutil-source/install
COPY projects/start-os/build/image-recipe/setup-user /setup-user
COPY projects/start-os/build/tests/image-user-test.sh /image-user-test.sh
RUN /image-user-test.sh /setup-user
COPY projects/start-os/build/lib/scripts/enable-kiosk /enable-kiosk
COPY projects/start-os/build/tests/image-kiosk-test.sh /image-kiosk-test.sh
RUN bash /image-kiosk-test.sh /enable-kiosk
COPY projects/start-os/build/image-recipe/mokutil/revision /mokutil-revision
COPY projects/start-os/build/tests/mokutil-*.mjs /
ENTRYPOINT ["node"]
