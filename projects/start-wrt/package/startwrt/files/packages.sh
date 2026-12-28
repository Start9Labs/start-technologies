# Assumes StartWRT is in apk's database and world.

# Configs StartWRT's dependencies install, as config:package.
dependency_configs='nlbwmon:nlbwmon ddns:ddns-scripts smartdns:smartdns'

# Succeeds when nothing but StartWRT keeps an installed package.
only_startwrt() {
	local depth=${2:-0} rdeps rdep
	[ "$depth" -lt 8 ] || return 1
	apk info -e "$1" >/dev/null 2>&1 || return 1
	sed -E 's/[<>=~].*//' /etc/apk/world 2>/dev/null | grep -qxF "$1" && return 1
	rdeps=$(apk info -q -r "$1" 2>/dev/null) || return 1
	for rdep in $(echo "$rdeps" | sed -E 's/-[0-9][^-]*(-r[0-9]+)?$//'); do
		[ "$rdep" = startwrt ] || only_startwrt "$rdep" $((depth + 1)) || return 1
	done
}
