# Built by build/build-apk.sh in the OpenWrt SDK and by the K1 image build,
# which pass:
#   STARTWRT_SRC      — absolute path to projects/start-wrt in the monorepo
#   STARTWRT_PREBUILT — absolute path to the cross-compiled startwrt binary,
#                       which has startwrt-dnsfwd beside it
#   STARTWRT_VERSION  — version from backend/ctrl/Cargo.toml
#   STARTWRT_PKGARCH  — OpenWrt package architecture the package is labelled
#                       with; the image build leaves it unset
#
# DEPENDS names what the binary runs that a stock OpenWrt image lacks. The K1
# image selects startwrt-image and takes StartWRT's dependencies from here.

include $(TOPDIR)/rules.mk

PKG_NAME:=startwrt
PKG_VERSION:=$(if $(STARTWRT_VERSION),$(STARTWRT_VERSION),0.0.0)
PKG_RELEASE:=1
PKG_LICENSE:=MIT
PKG_MAINTAINER:=Start9 Labs, Inc.

include $(INCLUDE_DIR)/package.mk

define Package/startwrt
  PKGARCH:=$(if $(STARTWRT_PKGARCH),$(STARTWRT_PKGARCH),$(ARCH_PACKAGES))
  SECTION:=net
  CATEGORY:=Network
  TITLE:=StartWRT router management (daemon + embedded web UI + CLI)
  URL:=https://start9.com
  DEPENDS:=+conntrack +nlbwmon +wireguard-tools +kmod-wireguard \
	+avahi-utils +avahi-dbus-daemon +ip-full +ip-bridge +ddns-scripts \
	+ddns-scripts-cloudflare +ddns-scripts-noip +ddns-scripts-services \
	+kmod-nft-socket +kmod-nft-bridge +kmod-veth +ppp +ppp-mod-pppoe +6rd +6in4 \
	+iw +wireless-regdb
endef

define Package/startwrt/description
 Start9's router management layer for OpenWrt: a single daemon+CLI binary
 with an embedded web UI (DHCP/DNS/devices, WiFi, WireGuard VPN, remote
 access, port control) for 64-bit ARM and x86 routers. Installing it moves LuCI
 behind StartWRT's web server and announces http://router.lan/, where a
 setup screen lists every change StartWRT would make before you confirm.
endef

define Package/startwrt-image
  SECTION:=net
  CATEGORY:=Network
  TITLE:=StartWRT firmware image for the SpaceMiT K1
  URL:=https://start9.com
  DEPENDS:=@TARGET_spacemit +startwrt +sfdisk +partx-utils
endef

define Package/startwrt-image/description
 What a Start9 firmware image adds to StartWRT: the factory configuration a
 fresh or reset router starts from, StartWRT's firewall includes, the serial
 setup console, the reset button and eMMC flashing.
endef

# The binary is cross-built by build/build-rust.sh.
define Build/Compile
endef

STARTWRT_SERVICES := startwrt startwrt-dnsfwd startwrt-dnsinject startwrt-migrate
STARTWRT_NFT_STAGED := usr/share/startwrt/nftables.d
# Paths under nftables.d; empty while OpenWrt scans package metadata.
STARTWRT_NFT_INCLUDES = $(if $(STARTWRT_SRC),$(shell cd $(STARTWRT_SRC)/backend/nftables && find . -name '*.nft' | sed 's|^\./||' | sort))

define Package/startwrt/install
	$(INSTALL_DIR) $(1)/usr/bin
	$(INSTALL_BIN) $(STARTWRT_PREBUILT) $(1)/usr/bin/startwrt
	$(LN) startwrt $(1)/usr/bin/startwrt-ctrld
	$(LN) startwrt $(1)/usr/bin/startwrt-cli
	$(INSTALL_BIN) $(dir $(STARTWRT_PREBUILT))startwrt-dnsfwd $(1)/usr/bin/startwrt-dnsfwd
	$(INSTALL_DIR) $(1)/etc/init.d
	$(INSTALL_BIN) $(addprefix $(STARTWRT_SRC)/backend/files/etc/init.d/,$(STARTWRT_SERVICES)) $(1)/etc/init.d/
	$(INSTALL_DIR) $(1)/etc/hotplug.d/iface
	$(INSTALL_BIN) $(STARTWRT_SRC)/backend/hotplug/99-startwrt-* $(1)/etc/hotplug.d/iface/
	# Staged outside fw4's view; adopt or startwrt-image links them into /usr/share/nftables.d.
	$(INSTALL_DIR) $(1)/$(STARTWRT_NFT_STAGED)
	$(CP) $(STARTWRT_SRC)/backend/nftables/* $(1)/$(STARTWRT_NFT_STAGED)/
	$(INSTALL_DIR) $(1)/lib/upgrade/keep.d
	# One path per line.
	grep '^/' $(STARTWRT_SRC)/backend/files/lib/upgrade/keep.d/startwrt > $(1)/lib/upgrade/keep.d/startwrt
	chmod 0644 $(1)/lib/upgrade/keep.d/startwrt
	$(INSTALL_DATA) ./files/packages.sh $(1)/usr/share/startwrt/packages.sh
	$(INSTALL_DIR) $(1)/lib/apk/commit_hooks.d
	$(INSTALL_BIN) ./files/commit-hook $(1)/lib/apk/commit_hooks.d/startwrt
endef

define Package/startwrt-image/install
	$(foreach include,$(STARTWRT_NFT_INCLUDES),$(INSTALL_DIR) $(1)/usr/share/nftables.d/$(dir $(include)) && $(LN) /$(STARTWRT_NFT_STAGED)/$(include) $(1)/usr/share/nftables.d/$(include);)
	$(INSTALL_DIR) $(1)/etc/init.d
	$(INSTALL_BIN) $(STARTWRT_SRC)/backend/files/etc/init.d/startwrt-fdl-reset $(1)/etc/init.d/
	$(INSTALL_DIR) $(1)/usr/sbin
	$(INSTALL_BIN) $(STARTWRT_SRC)/backend/files/usr/sbin/startwrt-serial $(1)/usr/sbin/
	$(INSTALL_DIR) $(1)/lib/upgrade/keep.d
	$(INSTALL_DATA) $(STARTWRT_SRC)/backend/files/lib/upgrade/keep.d/startwrt-image $(1)/lib/upgrade/keep.d/
endef

# Copied over the rootfs at image assembly, after apk unpacks the packages
# that own these paths.
define Package/startwrt-image/install-overlay
	$(INSTALL_DIR) $(1)/etc/config
	$(INSTALL_DATA) $(STARTWRT_SRC)/backend/firstboot_config/* $(1)/etc/config/
	$(INSTALL_DATA) $(STARTWRT_SRC)/backend/files/etc/inittab $(1)/etc/
endef

# Shared by the install and removal scripts.
define STARTWRT_PACKAGES_SH
# Every Start9 firmware image bakes it into the read-only rootfs.
firmware=/rom/usr/sbin/startwrt-serial
keep_list=/lib/upgrade/keep.d/startwrt
# The postrm runs after the config is removed.
removing=/tmp/startwrt.removing
# Marks a fresh install for the commit hook.
installed=/tmp/startwrt.installed
# The commit hook's pre-commit record, which a removal's post-commit never reads.
held_before=/tmp/startwrt.held-before
endef

define Package/startwrt/preinst
#!/bin/sh
[ -n "$${IPKG_INSTROOT}" ] && exit 0
$(STARTWRT_PACKAGES_SH)
# The daemon the upgrade starts migrates before it reconciles; the commit hook starts it after a failed one.
if [ -n "$$PKG_UPGRADE" ]; then
	touch /tmp/startwrt.upgrading
	/etc/init.d/startwrt stop 2>/dev/null
	# SmartDNS held the forwarders' ports in releases before startwrt-dnsfwd.
	if [ -x /etc/init.d/startwrt-smartdns ]; then
		/etc/init.d/startwrt-smartdns stop
		/etc/init.d/startwrt-smartdns disable
	fi
fi
# The removal scripts act on a stamped router alone.
[ -f "$$firmware" ] && exit 0
[ -f /etc/config/startwrt ] || touch /etc/config/startwrt
uci -q get startwrt.install >/dev/null || uci -q set startwrt.install=install
[ -n "$$(uci -q get startwrt.install.mode)" ] || uci -q set startwrt.install.mode=apk
uci -q commit startwrt
# A guest install's removal deletes the directories its CA created.
mkdir -p /etc/startwrt/stock-config
for dir in /etc/ssl/certs /etc/ssl/private /etc/ssl; do
	[ -d $$dir ] || echo $$dir >>/etc/startwrt/stock-config/.created
done
exit 0
endef

define Package/startwrt/postinst
#!/bin/sh
[ -n "$${IPKG_INSTROOT}" ] && exit 0
$(STARTWRT_PACKAGES_SH)
finish_managed_install() {
	# Include bytes can change behind unchanged fw4 links.
	/etc/init.d/firewall reload
	exit $$?
}
# An interface coming up mid-upgrade restarts SmartDNS through the old hotplug script.
if [ -n "$$PKG_UPGRADE" ]; then
	ubus call service delete '{"name":"startwrt-smartdns"}' 2>/dev/null
	tries=10
	while [ $$tries -gt 0 ] && pgrep -f '^/usr/sbin/smartdns -f -c /etc/smartdns/smartdns.conf' >/dev/null; do
		sleep 1
		tries=$$((tries - 1))
	done
fi
# An upgrade starts the package's services without enabling them, and releases before startwrt-dnsfwd lack it.
[ -n "$$PKG_UPGRADE" ] && /etc/init.d/startwrt-dnsfwd enable
if [ -f "$$firmware" ]; then
	/etc/init.d/startwrt restart || exit $$?
	finish_managed_install
fi
# A stock sysupgrade removes the package's keep list with the package.
added=/etc/startwrt/stock-config/.sysupgrade
mkdir -p $${added%/*}
if [ -n "$$(tail -c 1 /etc/sysupgrade.conf 2>/dev/null)" ]; then
	echo >>/etc/sysupgrade.conf
	: >$${added%/*}/.sysupgrade-newline
fi
while read -r path; do
	grep -qxF "$$path" /etc/sysupgrade.conf 2>/dev/null && continue
	echo "$$path" >>/etc/sysupgrade.conf
	echo "$$path" >>$$added
done <$$keep_list
# Set before installing for an unattended takeover; one install consumes it.
auto_adopt=$$(uci -q get startwrt.install.auto_adopt)
if [ -n "$$auto_adopt" ]; then
	uci -q delete startwrt.install.auto_adopt
	uci -q commit startwrt
fi
if [ "$$(uci -q get startwrt.install.adopted)" = "1" ]; then
	/usr/bin/startwrt-cli migrate ||
		echo "startwrt: migration failed — see 'logread -e startwrt'" >&2
	if ! /usr/bin/startwrt-cli adopt </dev/null; then
		echo "startwrt: repair refused; StartWRT still manages this router — 'startwrt-cli adopt --dry-run' lists the conflicts" >&2
		/etc/init.d/startwrt enable
		/etc/init.d/startwrt start
	fi
	finish_managed_install
fi
# apk's database lists this transaction once it ends.
if [ -z "$$PKG_UPGRADE" ]; then
	first=
	[ -f /etc/startwrt/stock-config/.manifest ] || first=first
	echo "$$first" >$$installed
fi
# Without a terminal, an adopt that needs a root password is refused.
if [ "$$auto_adopt" = "1" ]; then
	/usr/bin/startwrt-cli adopt </dev/null && exit 0
	echo "startwrt: not adopted; starting in guest mode — confirm at http://router.lan/ or run 'startwrt-cli adopt' from a terminal" >&2
fi
if ! /usr/bin/startwrt-cli prepare; then
	echo "startwrt: prepare failed — run 'startwrt-cli prepare' manually" >&2
fi
exit 0
endef

define Package/startwrt/prerm
#!/bin/sh
[ -n "$${IPKG_INSTROOT}" ] && exit 0
$(STARTWRT_PACKAGES_SH)
[ "$$(uci -q get startwrt.install.mode)" = apk ] || exit 0
rm -f $$held_before $$removing
. /usr/share/startwrt/packages.sh
/etc/init.d/startwrt stop 2>/dev/null
/etc/init.d/startwrt disable 2>/dev/null
snapshot=/etc/startwrt/stock-config
adopted=
[ -e $$snapshot/.adopted ] || [ "$$(uci -q get startwrt.install.adopted)" = "1" ] && adopted=1
arrived=$$(sed -n 's/ absent$$//p' $$snapshot/.manifest 2>/dev/null)
created=$$(cat $$snapshot/.created 2>/dev/null)
sysupgrade_added=$$(cat $$snapshot/.sysupgrade 2>/dev/null)
sysupgrade_newline=
[ -e $$snapshot/.sysupgrade-newline ] && [ -z "$$adopted" ] && sysupgrade_newline=1
uci_lines() {
	while read -r command; do
		[ -z "$$command" ] || uci -q $$command
	done
}
# Puts back the options StartWRT changed, reading every one before writing any.
restore() {
	config=$$1 section=$$2 commands=
	shift 2
	[ -f $$snapshot/$$config ] || return 0
	for option in "$$@"; do
		commands="$$commands
delete $$config.$$section.$$option"
		for value in $$(uci -q -c $$snapshot get $$config.$$section.$$option); do
			case $$option in
			listen_* | server) verb=add_list ;;
			*) verb=set ;;
			esac
			commands="$$commands
$$verb $$config.$$section.$$option=$$value"
		done
	done
	echo "$$commands" | uci_lines
	uci -q commit $$config
}
# OpenWrt's defaults for what adopt changed, on a router that lost its snapshot.
stock_uhttpd() {
	[ -f $$snapshot/uhttpd ] && return 0
	uci -q get uhttpd.@uhttpd[0].listen_http | grep -q '127\.0\.0\.1:8080' || return 0
	uci_lines <<-EOF
		delete uhttpd.@uhttpd[0].listen_http
		add_list uhttpd.@uhttpd[0].listen_http=0.0.0.0:80
		add_list uhttpd.@uhttpd[0].listen_http=[::]:80
		delete uhttpd.@uhttpd[0].listen_https
		add_list uhttpd.@uhttpd[0].listen_https=0.0.0.0:443
		add_list uhttpd.@uhttpd[0].listen_https=[::]:443
		set uhttpd.@uhttpd[0].cert=/etc/uhttpd.crt
		set uhttpd.@uhttpd[0].key=/etc/uhttpd.key
	EOF
	uci -q commit uhttpd
}
set -f
restore uhttpd @uhttpd[0] listen_http listen_https cert key ubus_prefix
restore luci main ubuspath
stock_uhttpd
set +f
# The snapshot's bytes, once option order is all that differs.
for config in uhttpd luci; do
	[ -f $$snapshot/$$config ] || continue
	[ "$$(uci -q -c $$snapshot show $$config | sort)" = "$$(uci -q show $$config | sort)" ] &&
		cp $$snapshot/$$config /etc/config/$$config
done
/etc/init.d/uhttpd restart 2>/dev/null
# A reinstall resumes the adopted configuration with StartWRT's state, identity and CA.
if [ -n "$$adopted" ]; then
	touch $$removing
	# The next install saves the two files this removal put back.
	rm -f $$snapshot/uhttpd $$snapshot/luci
	sed -i '/^uhttpd /d; /^luci /d' $$snapshot/.manifest 2>/dev/null
	uci -q delete startwrt.install.adopted && uci -q commit startwrt
else
	rm -rf /etc/startwrt /etc/config/startwrt
	rm -f /etc/ssl/certs/startwrt-* /etc/ssl/private/startwrt-*
	for dir in $$created; do
		rmdir $$dir 2>/dev/null
	done
fi
# A configuration StartWRT did not generate stays.
head -n 1 /etc/smartdns/smartdns.conf 2>/dev/null | grep -q '^# Auto-generated by StartWRT' &&
	rm -f /etc/smartdns/smartdns.conf
# The SmartDNS configuration adoption replaced.
smartdns_restored=
if [ -f $$snapshot/smartdns.conf ]; then
	mkdir -p /etc/smartdns
	mv $$snapshot/smartdns.conf /etc/smartdns/smartdns.conf
	smartdns_restored=1
fi
for entry in $$dependency_configs; do
	config=$${entry%%:*}
	only_startwrt $${entry#*:} || continue
	rm -f /etc/config/$$config.apk-new
	echo "$$arrived" | grep -qxF $$config && rm -f /etc/config/$$config
done
if [ -n "$$adopted" ]; then
	# Remote Access and schedule rules need StartWRT to enforce them.
	uci -q -X show firewall | sed -nE \
		"s/^firewall\.([^.=]+)\.name='startwrt_remote_[^']*'$$/\1/p; s/^firewall\.(sched_[^.=]*)\.name='WAN-Schedule-[^']*'$$/\1/p" |
		sort -u | while read -r section; do uci -q delete firewall.$$section; done
	uci -q commit firewall
	blackout=
	grep -q '# start-wrt-wifi-blackout' /etc/crontabs/root 2>/dev/null && blackout=1
	if grep -q '# start-wrt-' /etc/crontabs/root 2>/dev/null; then
		sed -i '/# start-wrt-/d' /etc/crontabs/root
		[ -s /etc/crontabs/root ] || rm -f /etc/crontabs/root
		/etc/init.d/cron restart 2>/dev/null
	fi
	[ -n "$$blackout" ] && ubus call network.wireless status 2>/dev/null | jsonfilter -e '@.*.up' | grep -qx false &&
		wifi up
	/etc/init.d/startwrt-dnsfwd stop 2>/dev/null
	/etc/init.d/startwrt-dnsfwd disable 2>/dev/null
	# Adoption by a release before startwrt-dnsfwd disabled the stock SmartDNS service.
	[ -n "$$smartdns_restored" ] && [ -x /etc/init.d/smartdns ] && /etc/init.d/smartdns enable 2>/dev/null
	# The dnsmasq instances forward to startwrt-dnsfwd, which stops with the package.
	set -f
	restore dhcp @dnsmasq[0] server noresolv cachesize
	for section in $$(uci -q show dhcp | sed -n 's/^dhcp\.\(dns_[^.=]*\)=dnsmasq$$/\1/p'); do
		for server in $$(uci -q get dhcp.$$section.server); do
			case $$server in
			127.0.0.1#*)
				uci -q del_list dhcp.$$section.server="$$server"
				uci -q delete dhcp.$$section.noresolv
				;;
			esac
		done
	done
	set +f
	uci -q commit dhcp
	find /usr/share/nftables.d -name '*startwrt*' -exec rm -f {} \;
fi
rm -f /tmp/dnsmasq.d/startwrt-guest.conf /tmp/dnsmasq.*.d/startwrt-guest.conf
uci -q show dhcp | sed -n "s/^dhcp\.[^.]*\.confdir='\([^',]*\).*/\1/p" | while read -r dir; do
	rm -f "$$dir/startwrt-guest.conf"
done
/etc/init.d/dnsmasq restart 2>/dev/null
# Of the lines the install added, those naming a path the removal left in place stay.
echo "$$sysupgrade_added" | while read -r path; do
	[ -z "$$path" ] || [ -e "$$path" ] || sed -i "\|^$$path\$$|d" /etc/sysupgrade.conf 2>/dev/null
done
# The file ended without a newline before the install added one.
[ -n "$$sysupgrade_newline" ] && printf '%s' "$$(cat /etc/sysupgrade.conf)" >/etc/sysupgrade.conf
exit 0
endef

define Package/startwrt/postrm
#!/bin/sh
[ -n "$${IPKG_INSTROOT}" ] && exit 0
$(STARTWRT_PACKAGES_SH)
[ -e $$removing ] || exit 0
rm -f $$removing
/etc/init.d/firewall reload 2>/dev/null
# A reload rebuilds fw4's rules but keeps other tables and emptied chains.
nft list tables 2>/dev/null | while read -r _ family table; do
	case $$table in startwrt*) nft delete table $$family $$table 2>/dev/null ;; esac
done
nft list table inet fw4 2>/dev/null | sed -n 's/^[[:space:]]*chain \(startwrt_[a-z0-9_]*\) {$$/\1/p' |
	while read -r chain; do nft delete chain inet fw4 $$chain 2>/dev/null; done
exit 0
endef

$(eval $(call BuildPackage,startwrt))
$(eval $(call BuildPackage,startwrt-image))
