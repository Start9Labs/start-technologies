# When this product's build inputs change, mirror them into its entry in
# .github/scripts/changed-products.mjs (see root AGENTS.md "Coupled changes").

STARTWRT_DIR := projects/start-wrt
STARTWRT_RUST_ARCH := riscv64gc
STARTWRT_ARCH := riscv64

startwrt_musl_bin = target/$(1)-unknown-linux-musl/$(PROFILE)/startwrt
STARTWRT_BIN := $(call startwrt_musl_bin,$(STARTWRT_RUST_ARCH))
STARTWRT_WEB_DIST := $(STARTWRT_DIR)/web/dist/startwrt/browser/immutable-assets.txt
STARTWRT_WEB_CONFIG := $(STARTWRT_DIR)/web/config.json
STARTWRT_BINDINGS_DIR := $(STARTWRT_DIR)/web/src/app/services/api
STARTWRT_BINDINGS := $(STARTWRT_BINDINGS_DIR)/bindings.ts $(STARTWRT_BINDINGS_DIR)/bindings.schemas.ts $(STARTWRT_BINDINGS_DIR)/events.ts $(STARTWRT_BINDINGS_DIR)/events.schemas.ts
STARTWRT_GIT_HASH_FILE := $(STARTWRT_DIR)/build/env/GIT_HASH.txt

# Refresh GIT_HASH.txt on every make invocation (parse-time side-effect) so the
# stamp tracks HEAD; the file is then a prereq of config.json below, forcing a
# re-stamp whenever HEAD moves. (check-git-hash.sh rewrites the file only when
# the hash actually changes, so this is a no-op when HEAD is unchanged.)
_ := $(shell ./$(STARTWRT_DIR)/build/env/check-git-hash.sh)

STARTWRT_RUST_SRC := $(call ls-files, $(STARTWRT_DIR)/backend)
# Shared crates the backend path-depends on (see backend/ctrl/Cargo.toml):
# start-core (aliased `startos`, covered with patch-db by CORE_SRC from
# build/common.mk), plus rpc-toolkit and imbl-value. Without these prereqs a
# shared-crate edit leaves `make start-wrt`/`start-wrt-update` with a stale binary.
STARTWRT_SHARED_RUST_SRC := $(CORE_SRC)
STARTWRT_WEB_SRC := $(call ls-files, $(STARTWRT_DIR)/web)
# What the startwrt and startwrt-image packages install, besides the binary.
STARTWRT_PACKAGE_SRC := $(call ls-files, $(STARTWRT_DIR)/package) $(call ls-files, $(STARTWRT_DIR)/backend/files) \
	$(call ls-files, $(STARTWRT_DIR)/backend/hotplug) $(call ls-files, $(STARTWRT_DIR)/backend/nftables) \
	$(call ls-files, $(STARTWRT_DIR)/backend/firstboot_config)

STARTWRT_OPENWRT := $(STARTWRT_DIR)/openwrt
STARTWRT_IMAGE_DIR := $(STARTWRT_OPENWRT)/bin/targets/spacemit

# Release-asset basename, following the startos convention from
# build/env/basename.sh (<project>-<version>-<githash7>_<platform>) — composed
# here from start-wrt's own stamps rather than by calling basename.sh, which
# reads StartOS's PLATFORM/ENVIRONMENT/GIT_HASH build state and a manifest path
# that doesn't exist for start-wrt. The version sed matches the "Determine
# version" step in .github/workflows/start-wrt.yaml (same manifest, same
# anchored pattern); the hash comes from the parse-time-refreshed stamp above
# (truncation to 7 chars drops any -modified marker, as basename.sh does).
STARTWRT_VERSION := $(shell sed -n 's/^version = "\([^"]*\)".*/\1/p' $(STARTWRT_DIR)/backend/ctrl/Cargo.toml | head -1)
STARTWRT_SHORT_HASH := $(shell head -c 7 $(STARTWRT_GIT_HASH_FILE))
STARTWRT_BASENAME := startwrt-$(STARTWRT_VERSION)-$(STARTWRT_SHORT_HASH)_spacemit-k1

# OpenWrt's own output names (what `make -C openwrt` produces)…
STARTWRT_SDCARD_SRC := openwrt-spacemit-k1-sbc-bananapi-f3-squashfs-sdcard.img
STARTWRT_SYSUPGRADE_SRC := openwrt-spacemit-k1-sbc-bananapi-f3-squashfs-sysupgrade.img.gz
# …renamed on copy into results/ to the release-asset names, gzipping the sdcard
# image on the way (OpenWrt gzips the sysupgrade image itself, but leaves the
# sdcard image raw — CONFIG_TARGET_IMAGES_GZIP is off). Keep the
# -sdcard.img.gz / -sysupgrade.img.gz endings: the top-level
# scripts/manage-release.sh `wrt` kind (release_files + the slot-inference
# hardlinks in cmd_register) matches on those suffixes.
STARTWRT_SDCARD_NAME := $(STARTWRT_BASENAME)-sdcard.img.gz
STARTWRT_SYSUPGRADE_NAME := $(STARTWRT_BASENAME)-sysupgrade.img.gz
STARTWRT_IMAGES := results/$(STARTWRT_SDCARD_NAME) results/$(STARTWRT_SYSUPGRADE_NAME)

# Remote deploy target (binary only — web UI is embedded in the binary).
STARTWRT_REMOTE ?= root@192.168.0.1

.PHONY: start-wrt
start-wrt: $(STARTWRT_BIN)

$(STARTWRT_BIN): $(STARTWRT_RUST_SRC) $(STARTWRT_SHARED_RUST_SRC) Cargo.toml Cargo.lock $(STARTWRT_WEB_DIST) \
	$(addprefix $(STARTWRT_DIR)/build/,build-rust.sh builder-alias.sh zigcc-k1.sh zigcxx-k1.sh verify-isa.sh)
	ARCH=$(STARTWRT_ARCH) RUST_ARCH=$(STARTWRT_RUST_ARCH) PROFILE=$(PROFILE) ./$(STARTWRT_DIR)/build/build-rust.sh
	@touch $(STARTWRT_BIN)

define STARTWRT_GENERATE_BINDINGS
bash $(STARTWRT_DIR)/build/generate-bindings.sh $(STARTWRT_BINDINGS)
npm exec -- prettier --config .prettierrc.json -w $(STARTWRT_BINDINGS)
endef

.PHONY: start-wrt-rpc-bindings start-wrt-rpc-bindings-check
start-wrt-rpc-bindings: node_modules/.package-lock.json
	$(STARTWRT_GENERATE_BINDINGS)

start-wrt-rpc-bindings-check: node_modules/.package-lock.json
	$(STARTWRT_GENERATE_BINDINGS)
	@if [ -n "$$(git status --porcelain -- $(STARTWRT_BINDINGS))" ]; then \
		echo "StartWRT bindings are out of date — run 'make start-wrt-rpc-bindings' and commit the result:"; \
		git --no-pager diff --stat -- $(STARTWRT_BINDINGS); git status --porcelain -- $(STARTWRT_BINDINGS); \
		exit 1; \
	fi

# apk installs a package labelled with the architecture in the router's /etc/apk/arch.
STARTWRT_APK_ARCHES := aarch64_cortex-a53 aarch64_cortex-a72 aarch64_cortex-a76 aarch64_generic x86_64
# The Rust architecture of the binary a label's package carries.
startwrt_apk_rust_arch = $(patsubst aarch64_%,aarch64,$(1))
STARTWRT_APK_RUST_ARCHES := $(sort $(foreach arch,$(STARTWRT_APK_ARCHES),$(call startwrt_apk_rust_arch,$(arch))))
STARTWRT_APK_BINS := $(foreach arch,$(STARTWRT_APK_RUST_ARCHES),$(call startwrt_musl_bin,$(arch)))

.PHONY: $(addprefix start-wrt-,$(STARTWRT_APK_RUST_ARCHES))
$(addprefix start-wrt-,$(STARTWRT_APK_RUST_ARCHES)): start-wrt-%: $(call startwrt_musl_bin,%)

$(STARTWRT_APK_BINS): $(call startwrt_musl_bin,%): $(STARTWRT_RUST_SRC) $(STARTWRT_SHARED_RUST_SRC) Cargo.toml Cargo.lock \
		$(STARTWRT_WEB_DIST) $(addprefix $(STARTWRT_DIR)/build/,build-rust.sh builder-alias.sh)
	ARCH=$* RUST_ARCH=$* PROFILE=$(PROFILE) ./$(STARTWRT_DIR)/build/build-rust.sh
	@touch $@

# The SDK workspace in $(STARTWRT_DIR)/sdk/ is disposable, like openwrt/.
STARTWRT_APK_PREFIX := results/startwrt-$(STARTWRT_VERSION)-$(STARTWRT_SHORT_HASH)_
STARTWRT_APKS := $(STARTWRT_APK_ARCHES:%=$(STARTWRT_APK_PREFIX)%.apk)
# The signed feed these packages install and update from: what manage-release.sh
# uploads to apk/stable/ in its STARTWRT_S3_BUCKET, served under a Start9 hostname.
STARTWRT_FEED_URL := https://wrt.packages.start9.com/apk/stable
# Its signing key, and the one the packages trust, is this keyring's P-521 signing subkey.
STARTWRT_FEED_KEYRING := apt/start9.gpg
# CI numbers its builds, so a rebuilt version upgrades the build before it.
STARTWRT_PKG_RELEASE ?= 1

# The package labelled $(1), carrying the binary $(2), installing and updating from the feed $(3).
define startwrt_apk
$(STARTWRT_APK_PREFIX)$(1).apk: $(2) $(STARTWRT_PACKAGE_SRC) $(addprefix $(STARTWRT_DIR)/build/,build-apk.sh openwrt-sdk.sh openwrt-sdk-version) \
		$(if $(3),$(STARTWRT_FEED_KEYRING) $(STARTWRT_DIR)/build/apk-key.mjs)
	STARTWRT_PREBUILT=$(2) STARTWRT_VERSION=$(STARTWRT_VERSION) \
		STARTWRT_RELEASE=$(STARTWRT_PKG_RELEASE) STARTWRT_FEED=$(3) \
		STARTWRT_FEED_KEYRING=$(if $(3),$(STARTWRT_FEED_KEYRING)) \
		STARTWRT_PKGARCHES=$(1) OUT_PREFIX=$(STARTWRT_APK_PREFIX) \
		./$(STARTWRT_DIR)/build/build-apk.sh
endef

.PHONY: start-wrt-apk
start-wrt-apk: $(STARTWRT_APKS)
$(foreach arch,$(STARTWRT_APK_ARCHES),$(eval $(call startwrt_apk,$(arch),$(call startwrt_musl_bin,$(call startwrt_apk_rust_arch,$(arch))),$(STARTWRT_FEED_URL))))

# The K1 firmware's architecture; its package is for deploys alone, never published.
STARTWRT_K1_APK_ARCH := riscv64_generic
STARTWRT_K1_APK := $(STARTWRT_APK_PREFIX)$(STARTWRT_K1_APK_ARCH).apk
$(eval $(call startwrt_apk,$(STARTWRT_K1_APK_ARCH),$(STARTWRT_BIN),))

STARTWRT_APK_REMOTE = $(if $(filter file,$(origin STARTWRT_REMOTE)),$(error start-wrt-update-apk needs STARTWRT_REMOTE=root@<router>),$(STARTWRT_REMOTE))
STARTWRT_APK_DEPLOY_ARCHES := $(STARTWRT_APK_ARCHES) $(STARTWRT_K1_APK_ARCH)
STARTWRT_APK_DEPLOYS := $(addprefix .start-wrt-update-apk/,$(STARTWRT_APK_DEPLOY_ARCHES))

.PHONY: start-wrt-update-apk $(STARTWRT_APK_DEPLOYS)
start-wrt-update-apk:
	@arch=$$(ssh "$(STARTWRT_APK_REMOTE)" cat /etc/apk/arch) || { \
		echo "ERROR: $(STARTWRT_APK_REMOTE) is unreachable or does not run an apk-based OpenWrt" >&2; exit 1; }; \
	case " $(STARTWRT_APK_DEPLOY_ARCHES) " in *" $$arch "*) ;; *) \
		echo "ERROR: no StartWRT package is built for $(STARTWRT_APK_REMOTE) ($$arch)" >&2; exit 1 ;; esac; \
	$(MAKE) --no-print-directory ".start-wrt-update-apk/$$arch"

# Recursive recipes run even in a dry run.
$(STARTWRT_APK_DEPLOYS): .start-wrt-update-apk/%: $(STARTWRT_APK_PREFIX)%.apk
	@if [ "$*" = "$(STARTWRT_K1_APK_ARCH)" ] && \
		! ssh "$(STARTWRT_APK_REMOTE)" 'test -f /rom/lib/apk/packages/startwrt-image.list'; then \
		echo "ERROR: RISC-V apk deploys require a package-built K1 image; upgrade the K1 firmware first" >&2; exit 1; \
	fi
	scp -O "$<" "$(STARTWRT_APK_REMOTE):/tmp/startwrt.apk"
	ssh "$(STARTWRT_APK_REMOTE)" 'apk add --allow-untrusted --force-reinstall /tmp/startwrt.apk; status=$$?; rm -f /tmp/startwrt.apk; exit $$status'

$(STARTWRT_WEB_DIST): $(STARTWRT_WEB_SRC) $(STARTWRT_BINDINGS) $(WEB_SHARED_SRC) $(IMMUTABLE_ASSETS_GENERATOR) .angular/.updated $(STARTWRT_WEB_CONFIG)
	npm --prefix . run build:wrt
	touch $(STARTWRT_WEB_DIST)

# Prod config: useMocks=false + gitHash stamped from the product's own
# build/env/GIT_HASH.txt (independent of the monorepo-root stamp). GIT_HASH.txt
# is a prereq so config.json is re-stamped whenever HEAD moves; it's refreshed
# at parse time via the $(shell ...) above.
$(STARTWRT_WEB_CONFIG): $(STARTWRT_GIT_HASH_FILE) $(STARTWRT_DIR)/web/config-sample.json $(STARTWRT_DIR)/web/update-config.sh
	./$(STARTWRT_DIR)/web/update-config.sh

.PHONY: start-wrt-test
start-wrt-test: $(STARTWRT_RUST_SRC) $(ENVIRONMENT_FILE)
	bash $(STARTWRT_DIR)/build/test-update-apk.sh
	./$(STARTWRT_DIR)/build/run-tests.sh

# Setup rebuilds pinned sources while preserving generated build state.
.PHONY: start-wrt-openwrt-setup
start-wrt-openwrt-setup: $(STARTWRT_OPENWRT)/.config
$(STARTWRT_OPENWRT)/.config: $(STARTWRT_DIR)/build/openwrt.diffconfig $(STARTWRT_DIR)/build/feeds.conf \
		$(STARTWRT_DIR)/build/openwrt-version $(STARTWRT_DIR)/build/openwrt-setup.sh \
		$(call ls-files, $(STARTWRT_DIR)/openwrt-patches) $(call ls-files, $(STARTWRT_DIR)/openwrt-overlay)
	./$(STARTWRT_DIR)/build/openwrt-setup.sh

# Full flashable image, the multi-hour step. The tree builds startwrt-image, and
# with it startwrt, from package/startwrt and the riscv64 binary.
.PHONY: start-wrt-image
start-wrt-image: $(STARTWRT_IMAGES)
$(STARTWRT_IMAGES) &: $(STARTWRT_OPENWRT)/.config $(STARTWRT_BIN) $(STARTWRT_PACKAGE_SRC)
	rsync -a --delete $(STARTWRT_DIR)/package/startwrt/ $(STARTWRT_OPENWRT)/package/startwrt/
	$(MAKE) -C $(STARTWRT_OPENWRT) defconfig
	$(MAKE) -C $(STARTWRT_OPENWRT) package/startwrt/clean
	$(MAKE) -C $(STARTWRT_OPENWRT) V=s -j$(shell nproc) \
		STARTWRT_SRC=$(CURDIR)/$(STARTWRT_DIR) STARTWRT_PREBUILT=$(CURDIR)/$(STARTWRT_BIN) \
		STARTWRT_VERSION=$(STARTWRT_VERSION)
	mkdir -p results
	gzip -9nc $(STARTWRT_IMAGE_DIR)/$(STARTWRT_SDCARD_SRC) > results/$(STARTWRT_SDCARD_NAME)
	cp $(STARTWRT_IMAGE_DIR)/$(STARTWRT_SYSUPGRADE_SRC) results/$(STARTWRT_SYSUPGRADE_NAME)

.PHONY: start-wrt-ca-test
start-wrt-ca-test:
	./$(STARTWRT_DIR)/build/test-ca-certificates.sh

# Deploy binary + restart daemon over SSH (atomic temp -> sync -> rename).
.PHONY: start-wrt-update
start-wrt-update: $(STARTWRT_BIN)
	cat $(STARTWRT_BIN) | \
	ssh $(STARTWRT_REMOTE) 'set -e; \
		trap "rm -f /usr/bin/.startwrt.new" EXIT; \
		cat > /usr/bin/.startwrt.new; \
		chmod +x /usr/bin/.startwrt.new; \
		sync; \
		mv /usr/bin/.startwrt.new /usr/bin/startwrt; \
		ln -sf startwrt /usr/bin/startwrt-ctrld; \
		ln -sf startwrt /usr/bin/startwrt-cli; \
		/etc/init.d/startwrt restart'

.PHONY: start-wrt-clean
start-wrt-clean:
	rm -f results/$(STARTWRT_SDCARD_NAME) results/$(STARTWRT_SYSUPGRADE_NAME)
	rm -f $(STARTWRT_APKS) $(STARTWRT_K1_APK)
	rm -rf $(STARTWRT_DIR)/sdk
	rm -rf $(STARTWRT_DIR)/web/dist
	rm -rf $(STARTWRT_OPENWRT)/build_dir $(STARTWRT_OPENWRT)/staging_dir $(STARTWRT_OPENWRT)/tmp $(STARTWRT_OPENWRT)/bin
	rm -f $(STARTWRT_OPENWRT)/.config

# The web app is part of the root Angular workspace; its prettier formatting runs
# through `web-format`/`web-format-check`. This target is just the Rust crate.
.PHONY: start-wrt-format start-wrt-format-check
start-wrt-format:
	$(FMT) cargo fmt -p startwrt-core -p uciedit -p uciedit_macros

start-wrt-format-check:
	$(FMT) cargo fmt --check -p startwrt-core -p uciedit -p uciedit_macros
