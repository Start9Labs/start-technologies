# OpenWrt package wrapping the prebuilt startwrt binary + the payload the
# image build stages via build/stage-files.sh (kept in sync by both consuming
# the same sources under backend/). Built with the upstream OpenWrt SDK by
# build/build-apk.sh, which passes:
#   STARTWRT_SRC      — absolute path to projects/start-wrt in the monorepo
#   STARTWRT_PREBUILT — absolute path to the cross-compiled startwrt binary
#   STARTWRT_VERSION  — version from backend/ctrl/Cargo.toml
#
# Installing this package on a live system hands the router to StartWRT: the
# postinst runs `startwrt-cli adopt` (see backend/ctrl/src/adopt.rs for the
# per-config-file strategy). The custom smartdns init is installed under our
# own name (/etc/init.d/startwrt-smartdns) because the stock script belongs to
# the smartdns package — adopt migrates the running service.
#
# NOTE: when a new runtime dependency lands (e.g. kmod-nft-socket for the SNI
# demux divert), add it to DEPENDS below in the same change that adds the
# nftables/feature file — the image's diffconfig and this list are the two
# places the dependency set lives.

include $(TOPDIR)/rules.mk

PKG_NAME:=startwrt
PKG_VERSION:=$(if $(STARTWRT_VERSION),$(STARTWRT_VERSION),0.0.0)
PKG_RELEASE:=1
PKG_LICENSE:=MIT
PKG_MAINTAINER:=Start9 Labs, Inc.

include $(INCLUDE_DIR)/package.mk

define Package/startwrt
  PKGARCH:=all
  SECTION:=net
  CATEGORY:=Network
  TITLE:=StartWRT router management (daemon + embedded web UI + CLI)
  URL:=https://start9.com
  DEPENDS:=+smartdns +conntrack +nlbwmon +wireguard-tools +kmod-wireguard \
	+avahi-utils +avahi-dbus-daemon +ip-full +ddns-scripts \
	+ddns-scripts-cloudflare +ddns-scripts-noip +ddns-scripts-services
endef

define Package/startwrt/description
 Start9's router management layer for OpenWrt: a single daemon+CLI binary
 with an embedded web UI (DHCP/DNS/devices, WiFi, WireGuard VPN, remote
 access, port control). Installing this package hands management of the
 router to StartWRT — the post-install step applies StartWRT's configuration
 defaults (preserving this board's port/bridge layout) and moves the LAN to
 192.168.0.1.
endef

# Nothing to compile — the binary is cross-built by the monorepo toolchain
# (projects/start-wrt/build/build-rust.sh) and installed prebuilt.
define Build/Compile
endef

define Package/startwrt/install
	$(INSTALL_DIR) $(1)/usr/bin
	$(INSTALL_BIN) $(STARTWRT_PREBUILT) $(1)/usr/bin/startwrt
	$(LN) startwrt $(1)/usr/bin/startwrt-ctrld
	$(LN) startwrt $(1)/usr/bin/startwrt-cli
	$(INSTALL_DIR) $(1)/etc/init.d
	$(INSTALL_BIN) $(STARTWRT_SRC)/backend/files/etc/init.d/startwrt $(1)/etc/init.d/startwrt
	$(INSTALL_BIN) $(STARTWRT_SRC)/backend/files/etc/init.d/smartdns $(1)/etc/init.d/startwrt-smartdns
	$(INSTALL_DIR) $(1)/etc/hotplug.d/iface
	$(INSTALL_BIN) $(STARTWRT_SRC)/backend/hotplug/99-startwrt-* $(1)/etc/hotplug.d/iface/
	$(INSTALL_DIR) $(1)/etc/nftables.d
	$(INSTALL_DATA) $(STARTWRT_SRC)/backend/nftables/*.nft $(1)/etc/nftables.d/
	$(INSTALL_DIR) $(1)/lib/upgrade/keep.d
	$(INSTALL_DATA) $(STARTWRT_SRC)/backend/files/lib/upgrade/keep.d/startwrt $(1)/lib/upgrade/keep.d/startwrt
	$(INSTALL_DIR) $(1)/usr/share/startwrt/config-defaults
	for f in dhcp dropbear firewall luci nlbwmon rpcd system uhttpd; do \
		$(INSTALL_DATA) $(STARTWRT_SRC)/backend/firstboot_config/$$$$f \
			$(1)/usr/share/startwrt/config-defaults/$$$$f || exit 1; \
	done
endef

define Package/startwrt/postinst
#!/bin/sh
# Image-time installs ($$IPKG_INSTROOT set) never adopt — the image bakes its
# own config; adoption is a live-system operation.
[ -n "$${IPKG_INSTROOT}" ] && exit 0
mkdir -p /etc/startwrt
echo apk > /etc/startwrt/install-mode
if ! /usr/bin/startwrt-cli adopt; then
	echo "startwrt: adopt failed — run 'startwrt-cli adopt' manually" >&2
fi
exit 0
endef

define Package/startwrt/prerm
#!/bin/sh
[ -n "$${IPKG_INSTROOT}" ] && exit 0
/etc/init.d/startwrt stop 2>/dev/null
/etc/init.d/startwrt disable 2>/dev/null
/etc/init.d/startwrt-smartdns stop 2>/dev/null
/etc/init.d/startwrt-smartdns disable 2>/dev/null
# Hand DNS back to the stock smartdns service if it's still installed.
[ -x /etc/init.d/smartdns ] && /etc/init.d/smartdns enable 2>/dev/null
exit 0
endef

$(eval $(call BuildPackage,startwrt))
