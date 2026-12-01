#!/bin/bash
set -euo pipefail

ROOT=$(realpath "$(dirname "${BASH_SOURCE[0]}")/../../../..")
TMP=$(mktemp -d)
trap 'rm -rf -- "$TMP"' EXIT
mkdir "$TMP/bin"
sed "s|/media/startos/root|$TMP/installed root|g" \
    "$ROOT/projects/start-os/build/lib/scripts/grub-probe-eos" > "$TMP/probe"
chmod +x "$TMP/probe"
cat > "$TMP/bin/grub-probe-default" <<'EOF'
#!/bin/sh
printf '%s\0' "$#" "$@" > "$PROBE_ARGUMENTS"
printf 'native probe diagnostic\n' >&2
exit "${PROBE_EXIT:-0}"
EOF
chmod +x "$TMP/bin/grub-probe-default"
export PATH="$TMP/bin:$PATH" PROBE_ARGUMENTS="$TMP/actual"
cd "$TMP"
touch first.cfg second.cfg

printf '%s\0' 8 '--target=fs' '/' 'path with spaces' '' '*.cfg' '?' 'quote"value' 'line
break' > expected
"$TMP/probe" '--target=fs' '/' 'path with spaces' '' '*.cfg' '?' 'quote"value' 'line
break' 2> diagnostic
cmp expected actual
printf 'native probe diagnostic\n' > expected-diagnostic
diff -u expected-diagnostic diagnostic

mkdir "$TMP/installed root"
printf '%s\0' 6 '--device' "$TMP/installed root" '' "$TMP/installed root" '/boot/' '*.cfg' > expected
"$TMP/probe" '--device' '/' '' '/' '/boot/' '*.cfg' 2> diagnostic
cmp expected actual

printf '%s\0' 0 > expected
"$TMP/probe" 2> diagnostic
cmp expected actual

status=0
PROBE_EXIT=23 "$TMP/probe" '--target=fs' 2> diagnostic || status=$?
[ "$status" = 23 ]
printf '%s\0' 1 '--target=fs' > expected
cmp expected actual
printf 'GRUB probe preserves argv, root mapping, diagnostics and exit status\n'
