# When this product's build inputs change, mirror them into its entry in
# .github/scripts/changed-products.mjs (see root AGENTS.md "Coupled changes").

STARTOS_REPACK_ROOT := $(shell /bin/bash -c 'source projects/start-os/build/lib/scripts/os-image-store; startos_repack_root /media/startos')
IMAGE_TYPE=$(shell if [ "$(PLATFORM)" = raspberrypi ]; then echo img; else echo iso; fi)
FIRMWARE_ROMS := projects/start-os/build/firmware/$(PLATFORM) $(shell jq --raw-output '.[] | select(.platform[] | contains("$(PLATFORM)")) | "./projects/start-os/build/firmware/$(PLATFORM)/" + .id + ".rom.gz"' projects/start-os/build/lib/firmware.json)
BUILD_SRC := $(call ls-files, projects/start-os/build/lib projects/start-os/build/etc) build/lib/scripts/forward-port build/lib/scripts/forward-port6 projects/start-os/build/lib/depends projects/start-os/build/lib/conflicts $(FIRMWARE_ROMS) projects/start-os/build/lib/migration-images/.done
IMAGE_RECIPE_SRC := $(call ls-files, projects/start-os/build/image-recipe/)
STARTD_SRC := projects/start-os/startd.service projects/start-os/services.slice projects/start-os/startos-shutdown.service projects/start-os/startos-restart.service $(BUILD_SRC)
STARTOS_RELEASE_NOTES := projects/start-os/release-notes/$(shell cat $(VERSION_FILE)).md
STARTOS_RELEASE_NOTES_SRC := scripts/changelog.mjs scripts/changelog-version.mjs shared-libs/crates/start-core/locales/release-notes.json .prettierrc.json package.json $(wildcard $(STARTOS_RELEASE_NOTES)) $(call ls-files, projects/start-os/changelog)
COMPILED_TARGETS := target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox target/$(RUST_ARCH)-unknown-linux-musl/release/start-container target/$(RUST_ARCH)-unknown-linux-musl/release/startos-backup-fs
CONTAINER_RUNTIME_DIST := projects/start-os/container-runtime/dist/index.js projects/start-os/container-runtime/dist/node_modules/.package-lock.json
STARTOS_TARGETS := $(STARTD_SRC) $(ENVIRONMENT_FILE) $(GIT_HASH_FILE) $(VERSION_FILE) $(STARTOS_RELEASE_NOTES_SRC) $(COMPILED_TARGETS) projects/start-os/container-runtime/rootfs.$(ARCH).squashfs $(PLATFORM_FILE) \
	$(shell if [ "$(PLATFORM)" = "raspberrypi" ]; then \
		echo target/aarch64-unknown-linux-musl/release/pi-beep; \
	fi) \
	$(shell /bin/bash -c 'if [[ "${ENVIRONMENT}" =~ (^|-)unstable($$|-) ]]; then \
		echo target/$(RUST_ARCH)-unknown-linux-musl/release/flamegraph; \
	fi') \
	$(shell /bin/bash -c 'if [[ "${ENVIRONMENT}" =~ (^|-)console($$|-) ]]; then \
		echo target/$(RUST_ARCH)-unknown-linux-musl/release/tokio-console; \
	fi')

.PHONY: start-os
# Build all StartOS OS-product artifacts (bins + web + container-runtime image).
start-os: $(STARTOS_TARGETS)

backup-fs-test: $(call ls-files, projects/start-os/backup-fs/src) projects/start-os/backup-fs/Cargo.toml $(BACKUP_PROTOCOL_SRC) $(CONFINED_FS_SRC) Cargo.toml Cargo.lock
	cargo test --profile unit-test -p startos-backup-fs --lib -- --skip mount_tests
	cargo test --profile unit-test -p confined-fs

container-runtime-test: projects/start-os/container-runtime/node_modules/.package-lock.json $(call ls-files, projects/start-os/container-runtime/src) projects/start-os/container-runtime/package.json projects/start-os/container-runtime/tsconfig.json
	cd projects/start-os/container-runtime && npm test

.PHONY: start-os-mokutil-test start-os-fde-deps-test start-os-fde-uki-test
start-os-mokutil-test: projects/start-os/build/image-recipe/with-debian-source $(call ls-files,projects/start-os/build/image-recipe/mokutil) projects/start-os/build/image-recipe/setup-user projects/start-os/build/tests/mokutil-install-test.sh projects/start-os/build/tests/image-user-test.sh projects/start-os/build/lib/scripts/enable-kiosk projects/start-os/build/tests/image-kiosk-test.sh projects/start-os/build/tests/mokutil-test.sh projects/start-os/build/tests/mokutil-test.mjs projects/start-os/build/tests/mokutil-fixture.mjs projects/start-os/build/tests/mokutil-file-fixture.c projects/start-os/build/tests/mokutil-file-fixture-build projects/start-os/build/tests/mokutil-cancel-test.mjs projects/start-os/build/tests/mokutil-interrupt-test.mjs projects/start-os/build/tests/mokutil.Dockerfile projects/start-os/build/tests/mokutil-retained.Dockerfile
	./projects/start-os/build/tests/mokutil-test.sh

start-os-fde-deps-test: projects/start-os/build/tests/fde-deps-test.sh projects/start-os/build/dpkg-deps/uefi.platforms projects/start-os/build/dpkg-deps/generate.sh projects/start-os/build/dpkg-deps/depends projects/start-os/build/dpkg-deps/conflicts $(wildcard projects/start-os/build/dpkg-deps/*.depends)
	./projects/start-os/build/tests/fde-deps-test.sh

start-os-fde-uki-test: start-os-fde-deps-test projects/start-os/build/lib/scripts/fde-build-uki projects/start-os/build/tests/fde-uki-test.sh projects/start-os/build/tests/fde-uki.Dockerfile
	./projects/start-os/build/tests/fde-uki-test.sh

.PHONY: start-os-fde-software-test start-os-fde-tpm-test start-os-fde-profiles-test start-os-fde-capture-test start-os-fde-verification-targets-test
start-os-fde-software-test: start-os-fde-tpm-test start-os-fde-profiles-test

start-os-fde-tpm-test: start-core-test-binary
	bash projects/start-os/build/tests/fde-tpm-test.sh "$(CORE_TEST_BINARY)"

start-os-fde-profiles-test: start-core-test-binary
	bash projects/start-os/build/tests/fde-profiles-test.sh "$(CORE_TEST_BINARY)"

# This target runs on the exclusive managed guest with prebuilt, transferred inputs.
start-os-fde-capture-test:
	@test "$(STARTOS_TEST_MANAGED_GUEST)" = 1 || { echo 'Requires an exclusive managed StartOS guest; never run on the build host.' >&2; exit 1; }
	@test -n "$(FDE_TEST_BINARY)" -a -n "$(FDE_STARTBOX)" -a -n "$(FDE_SOURCE_IMAGE)" || { echo 'Set FDE_TEST_BINARY, FDE_STARTBOX and FDE_SOURCE_IMAGE to existing guest paths.' >&2; exit 1; }
	STARTOS_TEST_MANAGED_GUEST=1 FDE_IMAGE_SCRIPTS="$(FDE_IMAGE_SCRIPTS)" bash projects/start-os/build/tests/fde-capture-test.sh "$(FDE_TEST_BINARY)" "$(FDE_STARTBOX)" "$(FDE_SOURCE_IMAGE)" $(FDE_CAPTURE_TESTS)

start-os-fde-verification-targets-test:
	node --test projects/start-os/build/tests/fde-verification-targets.test.mjs

start-os-scripts-test: start-os-fde-verification-targets-test

.PHONY: start-os-upgrade-identity-test
start-os-upgrade-identity-test: projects/start-os/build/tests/upgrade-identity.test.mjs projects/start-os/build/lib/scripts/upgrade projects/start-os/build/lib/scripts/chroot-and-upgrade projects/start-os/build/lib/scripts/os-image-store projects/start-os/build/lib/scripts/forget-server-identity shared-libs/crates/start-core/src/context/startup.rs shared-libs/crates/start-core/src/developer/mod.rs
	node --test projects/start-os/build/tests/upgrade-identity.test.mjs

.PHONY: start-os-image-upload-test
start-os-image-upload-test: projects/start-os/build/tests/image-upload.test.mjs projects/start-os/build/lib/scripts/receive-os-image projects/start-os/build/lib/scripts/os-image-store projects/start-os/build/lib/scripts/prune-boot $(wildcard projects/start-os/build/lib/scripts/os-image-*-name projects/start-os/build/lib/scripts/os-public-source-*-name) scripts/upload-os-image.sh scripts/update-from-gha.sh
	node --test --test-timeout=15000 projects/start-os/build/tests/image-upload.test.mjs

start-os-scripts-test: start-os-upgrade-identity-test start-os-image-upload-test

.PHONY: start-os-grub-query-test
start-os-grub-query-test: $(call ls-files,projects/start-os/build/image-recipe/grub-query) projects/start-os/debian/postinst projects/start-os/build/tests/grub-query.Dockerfile projects/start-os/build/tests/grub-query-test.sh projects/start-os/build/tests/grub-query-test.mjs projects/start-os/build/tests/grub-hostfs-read-test.c projects/start-os/build/tests/grub-hostfs-read-test.mk
	./projects/start-os/build/tests/grub-query-test.sh

.PHONY: start-os-grub-query-source
start-os-grub-query-source: projects/start-os/build/tests/grub-query-source.Dockerfile projects/start-os/build/image-recipe/with-debian-source
	docker build --output type=local,dest=target/grub-query-source -f projects/start-os/build/tests/grub-query-source.Dockerfile .

.PHONY: start-os-grub-probe-test
start-os-grub-probe-test: projects/start-os/build/tests/grub-probe-test.sh projects/start-os/build/lib/scripts/grub-probe-eos
	bash projects/start-os/build/tests/grub-probe-test.sh

.PHONY: start-os-grub-test
start-os-grub-test: start-os-grub-probe-test projects/start-os/build/tests/grub-overrides-test.sh projects/start-os/build/lib/grub-user.cfg projects/start-os/build/lib/scripts/nvme-isolation-test projects/start-os/debian/postinst projects/start-os/build/image-recipe/raspberrypi/squashfs/etc/default/grub.d/raspberrypi.cfg
	./projects/start-os/build/tests/grub-overrides-test.sh

start-os-scripts-test: start-os-mokutil-test start-os-grub-test start-os-fde-deps-test start-os-forward-transport-test start-os-kbuild-test projects/start-os/build/tests/dns-config-test.sh projects/start-os/build/lib/resolved.conf projects/start-os/container-runtime/deb-install.sh projects/start-os/container-runtime/update-image.sh projects/start-os/build/lib/scripts/normalize-fstab projects/start-os/build/tests/normalize-fstab-test.sh projects/start-os/build/image-recipe/raspberrypi/img/usr/lib/startos/scripts/init_resize.sh projects/start-os/build/tests/init-resize-test.sh projects/start-os/build/image-recipe/build.sh projects/start-os/build/tests/backports-pref-test.sh projects/start-os/build/lib/scripts/gather-debug-info projects/start-os/debian/postinst projects/start-os/build/tests/crash-diagnostics-test.sh projects/start-os/build/tests/btrfsmaintenance-test.sh projects/start-os/build/dpkg-deps/depends projects/start-os/build/tests/runtime-package-upgrade-test.sh projects/start-os/build/tests/migration-images-test.sh projects/start-os/build/save-migration-images.sh
	./projects/start-os/build/tests/migration-images-test.sh
	./projects/start-os/build/tests/normalize-fstab-test.sh
	./projects/start-os/build/tests/init-resize-test.sh
	./projects/start-os/build/tests/backports-pref-test.sh
	./projects/start-os/build/tests/crash-diagnostics-test.sh
	./projects/start-os/build/tests/dns-config-test.sh
	./projects/start-os/build/tests/btrfsmaintenance-test.sh
	./projects/start-os/build/tests/runtime-package-upgrade-test.sh

.PHONY: start-os-image-inputs-test
start-os-image-inputs-test: projects/start-os/build/tests/image-inputs-test.sh build/common.mk
	bash projects/start-os/build/tests/image-inputs-test.sh

start-os-scripts-test: start-os-image-inputs-test

.PHONY: start-os-forward-transport-test
start-os-forward-transport-test: build/lib/scripts/forward-port build/lib/scripts/forward-port6 projects/start-os/build/tests/forward-transport-test.sh
	./projects/start-os/build/tests/forward-transport-test.sh

projects/start-os/build/lib/migration-images/.done: projects/start-os/build/save-migration-images.sh
	./projects/start-os/build/save-migration-images.sh projects/start-os/build/lib/migration-images
	touch $@

# May be included from an isolated build directory.
include $(dir $(lastword $(MAKEFILE_LIST)))build/image-recipe/kernel-backports/build.mk

.PHONY: start-os-kbuild-test
start-os-kbuild-test: projects/start-os/build/tests/kernel-kbuild-test.sh projects/start-os/build/image-recipe/build.sh
	./projects/start-os/build/tests/kernel-kbuild-test.sh

start-os-deb: results/$(BASENAME).deb

results/$(BASENAME).deb: debian/build.sh build/common.mk build/bash-completion projects/start-os/build.mk $(call ls-files,projects/start-os/debian) $(STARTOS_TARGETS)
	PLATFORM=$(PLATFORM) REQUIRES=debian ./build/os-compat/run-compat.sh ./debian/build.sh

start-os-$(IMAGE_TYPE): results/$(BASENAME).$(IMAGE_TYPE)

start-os-squashfs: results/$(BASENAME).squashfs

results/$(BASENAME).$(IMAGE_TYPE) results/$(BASENAME).squashfs: $(IMAGE_RECIPE_SRC) results/$(BASENAME).deb
	ARCH=$(ARCH) ./projects/start-os/build/image-recipe/run-local-build.sh "results/$(BASENAME).deb"

# The OTA payload legacy (0.3.5.1) boxes pull via their frozen rsync updater: the
# 0.4.0 base squashfs repackaged onto the published 0.3.5.1 rootfs. See
# projects/start-os/build/assemble-migration-payload.sh; deploy the result with
# scripts/deploy-migration-payload.sh.
MIGRATION_FROM_TAG := v0.3.5.1

start-os-migration-squashfs: results/$(BASENAME).migration.squashfs

results/$(BASENAME).migration.squashfs: results/$(BASENAME).squashfs projects/start-os/build/assemble-migration-payload.sh projects/start-os/build/lib/scripts/migration-update-grub
	@if [ "$(PLATFORM)" = raspberrypi ]; then >&2 echo "migration payload: raspberrypi has no in-place migration — reflash required (#3443)"; exit 1; fi
	mkdir -p results/migration-base
	gh release download $(MIGRATION_FROM_TAG) --repo Start9Labs/start-technologies \
		--pattern 'startos-*_$(PLATFORM).iso' --dir results/migration-base --clobber
	docker run --rm -v "$(CURDIR)":/w -w /w -e OWNER_UID="$$(id -u)" -e OWNER_GID="$$(id -g)" start9/build-env bash -euc 'apt-get update -qq && apt-get install -yq --no-install-recommends xorriso && projects/start-os/build/assemble-migration-payload.sh --arch $(ARCH) --new-squashfs results/$(BASENAME).squashfs --old-image "$$(ls -1 results/migration-base/startos-*_$(PLATFORM).iso | head -n1)" --out $@'

# The caller must set DESTDIR when staging an image.
start-os-install: $(STARTOS_TARGETS) build/bash-completion
	$(call mkdir,$(DESTDIR)/usr/bin)
	$(call mkdir,$(DESTDIR)/usr/sbin)
	$(call cp,target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox,$(DESTDIR)/usr/bin/startbox)
	$(call ln,/usr/bin/startbox,$(DESTDIR)/usr/bin/startd)
	$(call ln,/usr/bin/startbox,$(DESTDIR)/usr/bin/start-cli)
	$(call install-bash-completion,start-cli)
	if [ "$(PLATFORM)" = "raspberrypi" ]; then $(call cp,target/aarch64-unknown-linux-musl/release/pi-beep,$(DESTDIR)/usr/bin/pi-beep); fi
	if /bin/bash -c '[[ "${ENVIRONMENT}" =~ (^|-)unstable($$|-) ]]'; then \
		$(call cp,target/$(RUST_ARCH)-unknown-linux-musl/release/flamegraph,$(DESTDIR)/usr/bin/flamegraph); \
	fi
	if /bin/bash -c '[[ "${ENVIRONMENT}" =~ (^|-)console($$|-) ]]'; then \
		$(call cp,target/$(RUST_ARCH)-unknown-linux-musl/release/tokio-console,$(DESTDIR)/usr/bin/tokio-console); \
	fi
	$(call cp,target/$(RUST_ARCH)-unknown-linux-musl/release/startos-backup-fs,$(DESTDIR)/usr/bin/startos-backup-fs)
	$(call ln,/usr/bin/startos-backup-fs,$(DESTDIR)/usr/sbin/mount.backup-fs)
	
	$(call mkdir,$(DESTDIR)/lib/systemd/system)
	$(call cp,projects/start-os/startd.service,$(DESTDIR)/lib/systemd/system/startd.service)
	$(call cp,projects/start-os/services.slice,$(DESTDIR)/lib/systemd/system/services.slice)
	$(call cp,projects/start-os/startos-shutdown.service,$(DESTDIR)/lib/systemd/system/startos-shutdown.service)
	$(call cp,projects/start-os/startos-restart.service,$(DESTDIR)/lib/systemd/system/startos-restart.service)
	if /bin/bash -c '[[ "${ENVIRONMENT}" =~ (^|-)unstable($$|-) ]]'; then \
		sed -i '/^Environment=/a Environment=RUST_BACKTRACE=full' $(DESTDIR)/lib/systemd/system/startd.service; \
	fi

	$(call mkdir,$(DESTDIR)/usr/lib)
	$(call rm,$(DESTDIR)/usr/lib/startos)
	$(call cp,projects/start-os/build/lib,$(DESTDIR)/usr/lib/startos)
	$(call mkdir,$(DESTDIR)/etc/startos)
	$(call rm,$(DESTDIR)/etc/startos/os-signers)
	$(call cp,projects/start-os/build/etc/startos/os-signers,$(DESTDIR)/etc/startos/os-signers)
	$(call cp,projects/start-os/build/firmware/$(PLATFORM),$(DESTDIR)/usr/lib/startos/firmware)
	$(call cp,build/lib/scripts/forward-port,$(DESTDIR)/usr/lib/startos/scripts/forward-port)
	$(call cp,build/lib/scripts/forward-port6,$(DESTDIR)/usr/lib/startos/scripts/forward-port6)
	$(call mkdir,$(DESTDIR)/usr/lib/startos/container-runtime)
	$(call cp,projects/start-os/container-runtime/rootfs.$(ARCH).squashfs,$(DESTDIR)/usr/lib/startos/container-runtime/rootfs.squashfs)

	$(call cp,build/env/PLATFORM.txt,$(DESTDIR)/usr/lib/startos/PLATFORM.txt)
	$(call cp,build/env/ENVIRONMENT.txt,$(DESTDIR)/usr/lib/startos/ENVIRONMENT.txt)
	$(call cp,build/env/GIT_HASH.txt,$(DESTDIR)/usr/lib/startos/GIT_HASH.txt)
	$(call cp,build/env/VERSION.txt,$(DESTDIR)/usr/lib/startos/VERSION.txt)
	@set -e; notes=$$(mktemp -d .release-notes.XXXXXX); trap 'rm -rf "$$notes"' EXIT; \
		node scripts/changelog.mjs notes projects/start-os "$$(cat $(VERSION_FILE))" > "$$notes/main.md"; \
		$(call cp,$$notes/main.md,$(DESTDIR)/usr/lib/startos/release-notes.md)

start-os-update-overlay: $(STARTOS_TARGETS)
	@echo "\033[33m!!! THIS WILL ONLY REFLASH YOUR DEVICE IN MEMORY !!!\033[0m"
	@echo "\033[33mALL CHANGES WILL BE REVERTED IF YOU RESTART THE DEVICE\033[0m"
	@if [ -z "$(REMOTE)" ]; then >&2 echo "Must specify REMOTE" && false; fi
	@if [ "`ssh $(REMOTE) 'cat /usr/lib/startos/VERSION.txt'`" != "`cat $(VERSION_FILE)`" ]; then >&2 echo "StartOS requires migrations: update-overlay is unavailable." && false; fi
	$(call ssh,"sudo systemctl stop startd")
	$(MAKE) start-os-install REMOTE=$(REMOTE) SSHPASS=$(SSHPASS) PLATFORM=$(PLATFORM)
	$(call ssh,"sudo systemctl start startd")

start-os-wormhole: target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox
	@echo "Paste the following command into the shell of your StartOS server:"
	@echo
	@wormhole send target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox 2>&1 | awk -Winteractive '/wormhole receive/ { printf "sudo /usr/lib/startos/scripts/chroot-and-upgrade \"cd /usr/bin && rm startbox && wormhole receive --accept-file %s && chmod +x startbox\"\n", $$3 }'

start-os-wormhole-deb: results/$(BASENAME).deb
	@echo "Paste the following command into the shell of your StartOS server:"
	@echo
	@wormhole send results/$(BASENAME).deb 2>&1 | awk -Winteractive '/wormhole receive/ { printf "sudo /usr/lib/startos/scripts/chroot-and-upgrade '"'"'cd $$(mktemp -d) && wormhole receive --accept-file %s && apt-get install -y --reinstall ./$(BASENAME).deb'"'"'\n", $$3 }'

start-os-wormhole-squashfs: results/$(BASENAME).squashfs
	$(eval SQFS_SUM := $(shell b3sum results/$(BASENAME).squashfs | head -c 32))
	$(eval SQFS_SIZE := $(shell du -s --bytes results/$(BASENAME).squashfs | awk '{print $$1}'))
	@echo "Paste the following command into the shell of your StartOS server:"
	@echo
	@wormhole send results/$(BASENAME).squashfs 2>&1 | awk -Winteractive '/wormhole receive/ { printf "sudo sh -c '"'"'/usr/lib/startos/scripts/prune-images $(SQFS_SIZE) && /usr/lib/startos/scripts/prune-boot && cd /media/startos/images && wormhole receive --accept-file %s && CHECKSUM=$(SQFS_SUM) /usr/lib/startos/scripts/upgrade ./$(BASENAME).squashfs $(SQFS_SUM)'"'"'\n", $$3 }'

start-os-update: $(STARTOS_TARGETS)
	@if [ -z "$(REMOTE)" ]; then >&2 echo "Must specify REMOTE" && false; fi
	$(call ssh,'sudo /usr/lib/startos/scripts/chroot-and-upgrade --create')
	$(MAKE) start-os-install REMOTE=$(REMOTE) SSHPASS=$(SSHPASS) DESTDIR=$(STARTOS_REPACK_ROOT) PLATFORM=$(PLATFORM)
	$(call ssh,'sudo $(STARTOS_REPACK_ROOT)/usr/lib/startos/scripts/chroot-and-upgrade --no-sync "apt-get install -y $(shell cat ./projects/start-os/build/lib/depends)"')

start-os-update-startbox: target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox # only update binary (faster than full update)
	@if [ -z "$(REMOTE)" ]; then >&2 echo "Must specify REMOTE" && false; fi
	$(call ssh,'sudo /usr/lib/startos/scripts/chroot-and-upgrade --create')
	$(call cp,target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox,$(STARTOS_REPACK_ROOT)/usr/bin/startbox)
	$(call ssh,'sudo $(STARTOS_REPACK_ROOT)/usr/lib/startos/scripts/chroot-and-upgrade --no-sync true')

start-os-update-deb: results/$(BASENAME).deb # better than update, but only available from debian
	@if [ -z "$(REMOTE)" ]; then >&2 echo "Must specify REMOTE" && false; fi
	$(call ssh,'sudo /usr/lib/startos/scripts/chroot-and-upgrade --create')
	$(call mkdir,$(STARTOS_REPACK_ROOT)/var/tmp/startos-deb)
	$(call cp,results/$(BASENAME).deb,$(STARTOS_REPACK_ROOT)/var/tmp/startos-deb/$(BASENAME).deb)
	$(call ssh,'sudo $(STARTOS_REPACK_ROOT)/usr/lib/startos/scripts/chroot-and-upgrade --no-sync "apt-get install -y --reinstall /var/tmp/startos-deb/$(BASENAME).deb"')

start-os-update-squashfs: results/$(BASENAME).squashfs
	@if [ -z "$(REMOTE)" ]; then >&2 echo "Must specify REMOTE" && false; fi
	SSHPASS="$(SSHPASS)" bash scripts/upload-os-image.sh "$(REMOTE)" "results/$(BASENAME).squashfs"

start-os-update-from-gha: # update from a CI build rather than a local one (RUN_ID=<id|url>, or BRANCH=<name> for that branch's latest)
	@if [ -z "$(REMOTE)" ]; then >&2 echo "Must specify REMOTE" && false; fi
	./scripts/update-from-gha.sh $(if $(RUN_ID),--run "$(RUN_ID)") $(if $(BRANCH),--branch "$(BRANCH)") $(REMOTE)

start-os-emulate-reflash: $(STARTOS_TARGETS)
	@if [ -z "$(REMOTE)" ]; then >&2 echo "Must specify REMOTE" && false; fi
	$(call ssh,'sudo /usr/lib/startos/scripts/chroot-and-upgrade --create')
	$(MAKE) start-os-install REMOTE=$(REMOTE) SSHPASS=$(SSHPASS) DESTDIR=$(STARTOS_REPACK_ROOT) PLATFORM=$(PLATFORM)
	$(call ssh,'sudo $(STARTOS_REPACK_ROOT)/usr/lib/startos/scripts/forget-server-identity')
	$(call ssh,'sudo rm -f /media/startos/config/overlay/etc/hostname')
	$(call ssh,'sudo $(STARTOS_REPACK_ROOT)/usr/lib/startos/scripts/chroot-and-upgrade --no-sync "apt-get install -y $(shell cat ./projects/start-os/build/lib/depends)"')

projects/start-os/container-runtime/debian.$(ARCH).squashfs: ./projects/start-os/container-runtime/download-base-image.sh
	ARCH=$(ARCH) ./projects/start-os/container-runtime/download-base-image.sh

projects/start-os/container-runtime/package-lock.json: projects/start-sdk/dist/package.json shared-libs/ts-modules/start-core/dist/package.json
	npm --prefix projects/start-os/container-runtime i
	touch projects/start-os/container-runtime/package-lock.json

projects/start-os/container-runtime/node_modules/.package-lock.json: projects/start-os/container-runtime/package-lock.json
	npm --prefix projects/start-os/container-runtime ci
	touch projects/start-os/container-runtime/node_modules/.package-lock.json

# TODO: make container-runtime its own makefile?
projects/start-os/container-runtime/dist/index.js: projects/start-os/container-runtime/node_modules/.package-lock.json $(call ls-files, projects/start-os/container-runtime/src) projects/start-os/container-runtime/package.json projects/start-os/container-runtime/tsconfig.json 
	npm --prefix projects/start-os/container-runtime run build

# Depends on dist/index.js: `run build` above does `rm -rf dist`, which wipes the
# vendored dist/node_modules, so the vendoring must (re-)run after every JS build —
# otherwise a src-only incremental rebuild (or a -j race) ships a dist with no deps.
projects/start-os/container-runtime/dist/node_modules/.package-lock.json projects/start-os/container-runtime/dist/package.json projects/start-os/container-runtime/dist/package-lock.json: projects/start-os/container-runtime/dist/index.js projects/start-os/container-runtime/package.json projects/start-os/container-runtime/package-lock.json projects/start-sdk/dist/package.json shared-libs/ts-modules/start-core/dist/package.json projects/start-os/container-runtime/install-dist-deps.sh
	./projects/start-os/container-runtime/install-dist-deps.sh
	touch projects/start-os/container-runtime/dist/node_modules/.package-lock.json

projects/start-os/container-runtime/rootfs.$(ARCH).squashfs: projects/start-os/build/lib/resolved.conf projects/start-os/container-runtime/debian.$(ARCH).squashfs projects/start-os/container-runtime/container-runtime.service projects/start-os/container-runtime/update-image.sh projects/start-os/container-runtime/update-image-local.sh projects/start-os/container-runtime/deb-install.sh $(CONTAINER_RUNTIME_DIST) target/$(RUST_ARCH)-unknown-linux-musl/release/start-container
	ARCH=$(ARCH) ./projects/start-os/container-runtime/update-image-local.sh

projects/start-os/build/lib/depends projects/start-os/build/lib/conflicts: $(ENVIRONMENT_FILE) $(PLATFORM_FILE) $(shell ls projects/start-os/build/dpkg-deps/*)
	PLATFORM=$(PLATFORM) ARCH=$(ARCH) projects/start-os/build/dpkg-deps/generate.sh

$(FIRMWARE_ROMS): projects/start-os/build/lib/firmware.json ./projects/start-os/build/download-firmware.sh $(PLATFORM_FILE)
	./projects/start-os/build/download-firmware.sh $(PLATFORM)

STARTBOX_INPUTS := $(CORE_SRC) $(COMPRESSED_WEB_UIS) projects/start-os/web/patchdb-ui-seed.json $(ENVIRONMENT_FILE) $(RUST_BIN_BUILDER_INPUTS)
START_CONTAINER_INPUTS := $(CORE_SRC) $(ENVIRONMENT_FILE) $(RUST_BIN_BUILDER_INPUTS)
RUST_BINS_start-os := start-os:startbox
RUST_OUTPUTS_start-os := target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox target/$(RUST_ARCH)-unknown-linux-musl/release/start-container
RUST_INPUTS_start-os := $(sort $(STARTBOX_INPUTS) $(START_CONTAINER_INPUTS))
# start-container ships in the release profile, independent of startbox's profile.
ifeq ($(PROFILE),release)
RUST_BINS_start-os += start-os:start-container
else
RUST_INPUTS_start-os += target/$(RUST_ARCH)-unknown-linux-musl/release/start-container
endif

target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox: $(STARTBOX_INPUTS)
	ARCH=$(ARCH) PROFILE=$(PROFILE) ./build/build-rust-bins.sh start-os:startbox
	touch target/$(RUST_ARCH)-unknown-linux-musl/$(PROFILE)/startbox

target/$(RUST_ARCH)-unknown-linux-musl/release/start-container: $(START_CONTAINER_INPUTS)
	ARCH=$(ARCH) PROFILE=release ./build/build-rust-bins.sh start-os:start-container
	touch target/$(RUST_ARCH)-unknown-linux-musl/release/start-container

# CI's cross-compiled image inputs. Must not run target-architecture code; CI
# builds the container-runtime rootfs on a native runner.
compiled-$(ARCH).tar.gz: $(COMPILED_TARGETS) $(CONTAINER_RUNTIME_DIST) $(ENVIRONMENT_FILE) $(GIT_HASH_FILE) $(VERSION_FILE)
	tar -czvf $@ $(COMPILED_TARGETS) projects/start-os/container-runtime/dist $(ENVIRONMENT_FILE) $(GIT_HASH_FILE) $(VERSION_FILE)

target/$(RUST_ARCH)-unknown-linux-musl/release/startos-backup-fs: $(call ls-files, projects/start-os/backup-fs) $(BACKUP_PROTOCOL_SRC) $(CONFINED_FS_SRC) Cargo.toml Cargo.lock $(ENVIRONMENT_FILE) $(RUST_ZIG_BUILDER_INPUTS)
	ARCH=$(ARCH) PROFILE=release ./projects/start-os/backup-fs/build-backup-fs.sh
	touch $@

# --- pi-beep: first-party crate, built like the other in-repo bins ---
target/aarch64-unknown-linux-musl/release/pi-beep: $(call ls-files, shared-libs/crates/pi-beep) $(ENVIRONMENT_FILE) $(RUST_ZIG_BUILDER_INPUTS)
	ARCH=aarch64 PROFILE=release ./shared-libs/crates/pi-beep/build-pi-beep.sh
	touch $@

# --- external cargo dev tools (crates.io) bundled into unstable/console images ---
target/$(RUST_ARCH)-unknown-linux-musl/release/tokio-console: ./build/build-cargo-dep.sh $(RUST_ZIG_BUILDER_INPUTS)
	ARCH=$(ARCH) ./build/build-cargo-dep.sh tokio-console
	touch $@

target/$(RUST_ARCH)-unknown-linux-musl/release/flamegraph: ./build/build-cargo-dep.sh $(RUST_ZIG_BUILDER_INPUTS)
	ARCH=$(ARCH) ./build/build-cargo-dep.sh flamegraph
	touch $@

.PHONY: start-os-clean
start-os-clean:
	rm -f results/startos-*
	rm -rf dpkg-workdir/startos-*
	rm -rf projects/start-os/web/dist projects/start-os/docs/book
	rm -rf projects/start-os/container-runtime/dist projects/start-os/container-runtime/node_modules
	rm -f projects/start-os/container-runtime/*.squashfs
	rm -rf projects/start-os/build/firmware projects/start-os/build/lib/firmware projects/start-os/build/lib/migration-images
	rm -rf projects/start-os/build/image-recipe/deb

# The ui/setup-wizard web apps and the container-runtime are formatted by
# `web-format`/`web-format-check` (root prettier config, run from the repo root so
# the root .prettierignore applies). This target is just the Rust crates.
.PHONY: start-os-format start-os-format-check
start-os-format:
	$(FMT) cargo fmt -p start-os -p startos-backup-fs

start-os-format-check:
	$(FMT) cargo fmt --check -p start-os -p startos-backup-fs
