#!/usr/bin/env bash
#
# manage-release.sh — drive a monorepo product through its release steps.
#
# Usage: ./scripts/manage-release.sh <subcommand> <project>
#
# See usage() for the subcommands. The <project> is one of the monorepo's
# releasable products; its version is read from that product's canonical
# manifest (Cargo.toml for the Rust products, package.json for the SDK) and its
# git tag / GitHub release is <project>/v<version> (the slash namespaces each
# product's tags; releases before July 2026 used <project>_v<version>).

# mapfile, inherit_errexit, and safe empty-array expansion under `set -u` all
# need bash >= 4.4; macOS's /bin/bash is 3.2, so fail fast before half-running.
if [ -z "${BASH_VERSINFO:-}" ] || [ "${BASH_VERSINFO[0]}" -lt 4 ] \
    || { [ "${BASH_VERSINFO[0]}" -eq 4 ] && [ "${BASH_VERSINFO[1]}" -lt 4 ]; }; then
    >&2 echo "manage-release.sh requires bash >= 4.4 (macOS: brew install bash)"
    exit 1
fi

set -euo pipefail
# Without this, a failure inside $(release_body) is silently swallowed and the
# release is created with broken notes.
shopt -s inherit_errexit

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

REPO="Start9Labs/start-technologies"
STARTOS_ALPHA_REGISTRY="${STARTOS_ALPHA_REGISTRY:-https://alpha-registry-x.start9.com}"
STARTOS_SOURCE_REGISTRY="${STARTOS_SOURCE_REGISTRY:-https://beta-registry.start9.com}"
STARTOS_TARGET_REGISTRY="${STARTOS_TARGET_REGISTRY:-https://registry.start9.com}"
S3_BUCKET="s3://startos-images"
S3_CDN="https://startos-images.nyc3.cdn.digitaloceanspaces.com"
# The origin behind S3_CDN, read when deciding what is already published.
S3_ORIGIN="https://startos-images.nyc3.digitaloceanspaces.com"
START9_GPG_KEY="5456DBFF1B9DF905041FA7765259ADFC2D63C217"
SDK_NPM_PACKAGE="@start9labs/start-sdk"
CHANGELOG_SUMMARY="<summary>Full changelog</summary>"
IMAGE_DOWNLOADS_HEADING="## Image Downloads"
# The GitHub release asset holding the edited notes for every locale. Tag CI
# (changelog.mjs sync) archives it onto master, so it must exist before the tag.
NOTES_ASSET="release-notes.json"
NOTE_LABELS="shared-libs/crates/start-core/locales/release-notes.json"

# The S3 origin, deliberately NOT the `*.cdn.*` host that apt/start9*.list point
# clients at. Do not "harmonize" the two. A promotion has to see the suite as it
# is right now: a cached InRelease is still a validly signed InRelease, so every
# signature and hash check below would pass while quietly promoting whatever
# build the edge happened to be holding. Signatures prove authenticity, not
# freshness. End users keep the CDN — apt is built to tolerate a stale mirror.
APT_BASE_URL="${APT_BASE_URL:-https://start9-debs.nyc3.digitaloceanspaces.com}"
# Belt and braces for any intermediary between here and the origin.
APT_NO_CACHE=(-H 'Cache-Control: no-cache' -H 'Pragma: no-cache')
APT_SUITE="stable"
# CI publishes every master build into `alpha` (.github/workflows/apt-publish-alpha.yml).
# A deb release promotes from there rather than rebuilding trust from a CI run,
# so the bytes testers have been running are the bytes that reach stable — the
# same source -> target promotion the OS and StartWRT releases use.
APT_ALPHA_SUITE="alpha"
APT_COMPONENT="main"

# StartWRT publishes flashable images to its own registry pair + S3 bucket. The
# chain mirrors the OS, minus the alpha tier: the CI deploy job (start-wrt.yaml)
# uploads a build's images to S3 AND registers + indexes them into the source
# (beta) registry, where beta routers (UCI `startwrt.system.registry` pointed at
# it) soak the version; the full `release` promotes source -> target
# (production). `register` is the manual fallback for CI's register/index steps
# (same commands; keep them in sync — see root AGENTS.md "Coupled changes"). It
# ships two gzipped images: an sdcard image (fresh install -> the registry `img`
# slot) and a sysupgrade image (OTA update -> the `squashfs` slot; see
# cmd_register for the hardlink trick that maps the .img.gz names onto those
# slots). Override either registry per run.
STARTWRT_SOURCE_REGISTRY="${STARTWRT_SOURCE_REGISTRY:-https://startwrt-beta-registry.start9.com}"
STARTWRT_TARGET_REGISTRY="${STARTWRT_TARGET_REGISTRY:-https://startwrt-registry.start9.com}"
STARTWRT_S3_BUCKET="s3://startwrt-images"
STARTWRT_S3_CDN="https://startwrt-images.nyc3.cdn.digitaloceanspaces.com"
STARTWRT_PLATFORM="spacemit,k1-x"
# The CI artifacts (start-wrt.yaml `image` job), one per image.
STARTWRT_BUILD_ARTIFACTS='startwrt-*.img.gz'
# The CI artifacts (start-wrt.yaml `apk` job), one per OpenWrt package architecture.
# They have no registry slot: a release takes them from the run that built its images
# until its GitHub release carries them.
STARTWRT_PACKAGE_ARTIFACTS='startwrt-*.apk'
# Where the signed apk feed those packages install and update from is uploaded;
# build.mk's STARTWRT_FEED_URL serves it. `feed` signs a release's packages into it
# with the production key, the P-521 signing subkey of build.mk's
# STARTWRT_FEED_KEYRING. CI's deploy signs beta builds into apk/beta/ with the
# alpha apt key's, which no package trusts.
STARTWRT_FEED_S3="${STARTWRT_S3_BUCKET}/apk/stable"
STARTWRT_APK_KEY="${STARTWRT_APK_KEY:-$HOME/.startos/startwrt-apk.key.pem}"
# Compat floor for `registry os version add`: the oldest installed version
# allowed to upgrade to this one. An explicit beta floor (not a `^` caret) keeps
# beta prerelease tags in range. The upper bound (<=$VERSION) is added in
# cmd_register. Mirrored in start-wrt.yaml's register step.
STARTWRT_COMPAT_FLOOR="${STARTWRT_COMPAT_FLOOR:->=0.1.0-beta.1}"

# Every OS image platform. Most ship an iso + squashfs; raspberrypi ships a
# flashable img + squashfs (no iso). See os_image_exts.
OS_PLATFORMS="x86_64 x86_64-nonfree x86_64-nvidia aarch64 aarch64-nonfree aarch64-nvidia raspberrypi riscv64 riscv64-nonfree"
CLI_TRIPLES="x86_64-unknown-linux-musl x86_64-apple-darwin aarch64-unknown-linux-musl aarch64-apple-darwin riscv64gc-unknown-linux-musl"
DEB_ARCHES="x86_64 aarch64 riscv64"

project_kind() {
    case "$1" in
        start-os) echo os ;;
        start-cli) echo cli ;;
        start-tunnel | start-registry) echo deb ;;
        start-sdk) echo npm ;;
        start-wrt) echo wrt ;;
        *) return 1 ;;
    esac
}

derive_version() {
    (cd "$REPO_ROOT" && node scripts/changelog.mjs version "projects/$1")
}

check_changelog_version() (
    cd "$REPO_ROOT"
    git fetch --tags origin
    node scripts/changelog.mjs check-version "projects/$PROJECT" "$VERSION"
)

composed_notes() (
    cd "$REPO_ROOT"
    node scripts/changelog.mjs release-notes "projects/$PROJECT" "$VERSION" \
        ${NOTES_REF:+--ref "$NOTES_REF"} ${NOTES_FILE:+--notes "$NOTES_FILE"}
)

registry_notes() (
    cd "$REPO_ROOT"
    node scripts/changelog.mjs registry-notes "projects/$PROJECT" "$VERSION" \
        ${NOTES_REF:+--ref "$NOTES_REF"} ${CHANGELOG_REF:+--changelog-ref "$CHANGELOG_REF"} \
        ${NOTES_FILE:+--notes "$NOTES_FILE"}
)

# GitHub can retain empty starter assets after failed uploads.
release_with_uploaded_assets() {
    jq -c '.assets |= map(select(.state == "uploaded"))'
}

# An empty download does not supply release notes.
download_notes_bundle() {
    gh release download -R "$REPO" "$TAG" --pattern "$NOTES_ASSET" --output "$1" --clobber 2>/dev/null \
        && [ -s "$1" ]
}

translation_locales() {
    jq -r '."release-notes.highlights-title" | keys[] | select(. != "en_US")' "$REPO_ROOT/$NOTE_LABELS"
}

notes_editor() {
    if [ -n "${VISUAL:-${EDITOR:-}}" ]; then
        echo "${VISUAL:-${EDITOR}}"
    elif command -v sensible-editor >/dev/null; then
        echo sensible-editor
    else
        echo vi
    fi
}

launch_editor() {
    local editor
    read -ra editor <<< "$(notes_editor)"
    "${editor[@]}" "$@"
}

# Translate English notes into a locale: <english> <previous translation> <locale>.
translate_notes() {
    local english=$1 previous=$2 locale=$3 labels prompt
    labels=$(jq -r --arg l "$locale" '
        "Highlights -> \(."release-notes.highlights-title"[$l]), Security -> \(."release-notes.security-title"[$l])"
    ' "$REPO_ROOT/$NOTE_LABELS")
    prompt="Translate the Start9 release notes in <english> from English into the ${locale} locale.
Output only the translated Markdown: no preamble, no commentary, no code fence around it.
Keep the Markdown structure, links, URLs, code spans, version numbers, and product names (StartOS, StartTunnel, StartWRT, start-cli, Start9) unchanged.
Copy every HTML comment (such as <!-- pre-update --> and <!-- /pre-update -->) verbatim and in place; never translate, move, or drop one.
Use these section titles: ${labels}.
<previous-translation> translated an earlier draft; reuse its wording wherever it still matches the English."
    {
        printf '<english>\n%s\n</english>\n' "$(cat "$english")"
        printf '<previous-translation>\n%s\n</previous-translation>\n' "$(cat "$previous")"
    } | claude -p --tools "" --no-session-persistence --output-format text "$prompt"
}

prerelease_tags() {
    local name number
    git -C "$REPO_ROOT" fetch -q --tags origin
    while read -r name; do
        number="${name#"${PROJECT}/v${VERSION}-rc."}"
        [[ "$number" =~ ^[1-9][0-9]*$ ]] || continue
        echo "$name"
    done < <(git -C "$REPO_ROOT" for-each-ref --sort=-version:refname --format='%(refname:short)' "refs/tags/${PROJECT}/v${VERSION}-rc.*")
}

# The newest earlier prerelease of this version with uploaded notes, if any.
previous_prerelease() {
    local name
    while read -r name; do
        [ "$name" != "$TAG" ] || continue
        if gh release view -R "$REPO" "$name" --json assets 2>/dev/null \
            | release_with_uploaded_assets | jq -r '.assets[].name' | grep -qxF "$NOTES_ASSET"; then
            echo "$name"
            return 0
        fi
    done < <(prerelease_tags)
}

# Published OS image links, checksums, and signatures are reusable for the same commit.
reusable_os_release() {
    local name sha release
    sha=$(tag_commit_sha)
    while read -r name; do
        [ "$name" != "$TAG" ] || continue
        [ "$(git -C "$REPO_ROOT" rev-parse "${name}^{commit}")" = "$sha" ] || continue
        release=$(gh release view -R "$REPO" "$name" --json tagName,isDraft,isPrerelease,assets,body \
            | release_with_uploaded_assets) || continue
        if jq -e --arg notes "$NOTES_ASSET" --arg heading "$IMAGE_DOWNLOADS_HEADING" '
            .isDraft == false and .isPrerelease == true and
            any(.assets[]; .name == $notes) and
            any(.assets[]; .name == "CHANGELOG.md") and
            any(.assets[]; .name == "signatures.tar.gz") and
            (.body | contains("\n" + $heading + "\n"))
        ' <<< "$release" >/dev/null; then
            echo "$release"
            return 0
        fi
    done < <(prerelease_tags)
}

# Build the English notes to start editing from: <bundle out> <english out> <ref>.
# A re-run starts from this release's uploaded notes. Otherwise the fragments
# picker chooses what to add, on top of the latest prerelease's notes if any.
seed_notes() {
    local bundle=$1 english=$2 ref=$3 previous since work base_args=()
    if download_notes_bundle "$bundle"; then
        jq -j .en_US "$bundle" > "$english"
        return
    fi
    work=$(dirname "$bundle")
    if [ -n "${REUSED_OS_RELEASE:-}" ]; then
        previous=$(jq -r .tagName <<< "$REUSED_OS_RELEASE")
    else
        previous=$(previous_prerelease)
    fi
    if [ -n "$previous" ]; then
        TAG="$previous" download_notes_bundle "$bundle"
        jq -j .en_US "$bundle" > "$work/base.md"
        base_args=(--base "$work/base.md")
        since=$(git -C "$REPO_ROOT" rev-parse "${previous}^{commit}")
        echo "Starting from the ${previous} notes."
    else
        echo '{"en_US": ""}' > "$bundle"
    fi
    (cd "$REPO_ROOT" && node scripts/changelog.mjs candidates "projects/$PROJECT" "$VERSION" \
        ${ref:+--ref "$ref"} ${since:+--since "$since"}) > "$work/candidates.json"
    VISUAL=$(notes_editor) node "$REPO_ROOT/scripts/release-notes-select.mjs" "$work/candidates.json" "$work/selection.json" \
        "$(project_display_name "$PROJECT") ${TAG#"${PROJECT}/"} release notes"
    (cd "$REPO_ROOT" && node scripts/changelog.mjs compose-notes "projects/$PROJECT" "$VERSION" \
        --selection "$work/selection.json" ${ref:+--ref "$ref"} \
        ${since:+--since "$since"} "${base_args[@]}") > "$english"
}

# English is the editable source; generated translations bypass the editor.
# Existing translations are kept while the English matches the bundle's en_US.
edit_notes_bundle() (
    local bundle=$1 dir locale file args=() filter="" pids=() pid
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' EXIT
    cp "$2" "$dir/en_US.md"
    jq -j .en_US "$bundle" > "$dir/source"
    echo "Opening the ${VERSION} release notes in your editor..."
    launch_editor "$dir/en_US.md"
    if [ "${NO_TRANSLATE:-}" != 1 ] && [ -s "$dir/en_US.md" ] && ! command -v claude >/dev/null; then
        >&2 echo "  ✗ claude CLI not found; install Claude Code or set NO_TRANSLATE=1 to publish English only."
        exit 1
    fi
    for locale in $(translation_locales); do
        if [ "${NO_TRANSLATE:-}" = 1 ]; then continue; fi
        if jq -e --arg l "$locale" 'has($l)' "$bundle" >/dev/null; then
            jq -j --arg l "$locale" '.[$l]' "$bundle" > "$dir/$locale.previous"
            if cmp -s "$dir/en_US.md" "$dir/source"; then
                cp "$dir/$locale.previous" "$dir/$locale.md"
                continue
            fi
        else
            : > "$dir/$locale.previous"
        fi
        if [ ! -s "$dir/en_US.md" ]; then
            : > "$dir/$locale.md"
            continue
        fi
        echo "Translating into ${locale}..."
        translate_notes "$dir/en_US.md" "$dir/$locale.previous" "$locale" > "$dir/$locale.md" &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do wait "$pid"; done
    for file in "$dir"/*.md; do
        locale=$(basename "$file" .md)
        if [ -s "$file" ] && [ "$(grep -o '<!--[^>]*-->' "$file")" != "$(grep -o '<!--[^>]*-->' "$dir/en_US.md")" ]; then
            >&2 echo "  ✗ The ${locale} notes' HTML comments differ from the English notes."
            exit 1
        fi
        args+=(--rawfile "$locale" "$file")
        filter+="${filter:+, }\"${locale}\": \$${locale}"
    done
    jq -n "${args[@]}" "{${filter}}" > "$bundle"
    (cd "$REPO_ROOT" && node scripts/changelog.mjs format-notes "$bundle")
)

curated_notes() {
    registry_notes | jq -j '.releaseNotes | if type == "string" then . else .en_US end'
}

project_display_name() {
    case "$1" in
        start-os) echo "StartOS" ;;
        start-wrt) echo "StartWRT" ;;
        start-tunnel) echo "StartTunnel" ;;
        start-sdk) echo "Start SDK" ;;
        *) echo "$1" ;;
    esac
}

cli_asset_name() {
    case "$1" in
        x86_64-unknown-linux-musl) echo x86_64-linux ;;
        aarch64-unknown-linux-musl) echo aarch64-linux ;;
        riscv64gc-unknown-linux-musl) echo riscv64-linux ;;
        x86_64-apple-darwin) echo x86_64-macos ;;
        aarch64-apple-darwin) echo aarch64-macos ;;
        *) return 1 ;;
    esac
}

deb_arch() {
    case "$1" in
        x86_64) echo amd64 ;;
        aarch64) echo arm64 ;;
        riscv64) echo riscv64 ;;
        *) return 1 ;;
    esac
}

# One row of the release notes' download table, in the order they are offered:
# hardware | image | platform. A reader knows what they own, not which platform
# tuple it is, so the hardware column leads and names the Start9 product where
# there is one. generated_sections fails on a platform with no row here, so a new
# image variant cannot ship undescribed.
OS_DOWNLOAD_ROWS=(
    "**Server One**, and most other Intel and AMD desktops, laptops, and mini PCs|x86_64 (AMD64), standard|x86_64-nonfree"
    "**Server Pure**, and other hardware that runs without proprietary firmware|x86_64 (AMD64), slim|x86_64"
    "An Intel or AMD server with an NVIDIA GPU|x86_64 (AMD64), NVIDIA|x86_64-nvidia"
    "ARM64 servers and single-board computers|aarch64 (ARM64), standard|aarch64-nonfree"
    "ARM64 hardware that runs without proprietary firmware|aarch64 (ARM64), slim|aarch64"
    "**NVIDIA DGX Spark**, and other ARM64 servers with an NVIDIA GPU|aarch64 (ARM64), NVIDIA|aarch64-nvidia"
    "**Raspberry Pi 4** — flashed to a microSD card, not a USB drive|Raspberry Pi|raspberrypi"
    "RISC-V servers and boards|RISC-V (RVA23), standard|riscv64-nonfree"
    "RISC-V hardware that runs without proprietary firmware|RISC-V (RVA23), slim|riscv64"
)

WRT_PACKAGES_HEADING="## OpenWrt Packages"
WRT_PACKAGES_GUIDE="https://docs.start9.com/start-wrt/installing-openwrt.html"

# One row of the StartWRT download table: hardware | image | asset slot |
# tooltip. The K1 is the only platform it builds for, so the rows differ by slot
# rather than by hardware — img is the fresh-install sdcard image, squashfs the
# sysupgrade payload. Mirrors OS_DOWNLOAD_ROWS.
WRT_DOWNLOAD_ROWS=(
    "**Start9 router**, and other BananaPi BPI-F3 boards (SpaceMiT K1, RISC-V)|microSD card — fresh install or reflash|img|gzip-compressed — balenaEtcher flashes it without unpacking"
    "A router already running StartWRT|Sysupgrade — the payload an in-app update fetches for itself|squashfs|"
)

# The image extensions a platform ships: squashfs everywhere, plus iso (most) or
# a flashable img (raspberrypi).
os_image_exts() {
    case "$1" in
        raspberrypi) echo "squashfs img" ;;
        *) echo "squashfs iso" ;;
    esac
}

os_image_file_ext() {
    case "$1" in
        img) echo img.gz ;;
        *) echo "$1" ;;
    esac
}

# Load a registry's OS index into $_INDEX_JSON, refetching only when asked for a
# different registry than the one held — a release reads a dozen asset URLs off
# it and each fetch is a round trip. Call it once at the top of a scope that
# loops over assets: asset_url runs inside $(...), so a fetch it does itself is
# discarded with that subshell, while one the caller did is inherited.
_INDEX_REGISTRY=""
_INDEX_JSON=""
load_registry_index() {
    if [ "$1" != "$_INDEX_REGISTRY" ]; then
        _INDEX_JSON=$(start-cli --registry="$1" registry os index 2>/dev/null || echo '{}')
        _INDEX_REGISTRY=$1
    fi
}

# The published URL of an indexed asset: <registry> <slot> <platform>. Empty if
# that registry carries no such asset for $VERSION.
#
# This — never a URL rebuilt from the bucket layout plus a local filename — is
# what a download link must point at. The published basename carries the build's
# commit hash (startos-0.4.0-514af0c_x86_64.iso), which nothing local
# reproduces, so a reconstructed URL 403s.
asset_url() {
    load_registry_index "$1"
    jq -r --arg v "$VERSION" --arg s "$2" --arg p "$3" \
        '.versions[$v][$s][$p].urls[0] // empty' <<< "$_INDEX_JSON"
}

# Every asset this version ships to a registry, one "<slot> <platform>" per line.
registry_slots() {
    local platform ext
    case "$KIND" in
        os)
            for platform in $OS_PLATFORMS; do
                for ext in $(os_image_exts "$platform"); do echo "$ext $platform"; done
            done
            ;;
        wrt) printf '%s\n' "img $STARTWRT_PLATFORM" "squashfs $STARTWRT_PLATFORM" ;;
    esac
}

# The assets a registry lacks for this version, space-separated.
missing_registry_assets() {
    local slot platform missing=""
    while read -r slot platform; do
        [ -n "$(asset_url "$1" "$slot" "$platform")" ] || missing="${missing} ${platform}.${slot}"
    done < <(registry_slots)
    echo "$missing"
}

resolve_os_commit() {
    local hash
    load_registry_index "$STARTOS_SOURCE_REGISTRY"
    hash=$(jq -r --arg v "$VERSION" '.versions[$v].gitHash // empty' <<< "$_INDEX_JSON")
    if [ -z "$hash" ]; then
        >&2 echo "  ✗ ${STARTOS_SOURCE_REGISTRY} has no gitHash for OS ${VERSION}; publish its image metadata first."
        return 1
    fi
    resolve_artifact_commit "$hash" "$STARTOS_SOURCE_REGISTRY" || return
    COMMIT=$hash
}

release_security() {
    (cd "$REPO_ROOT" && node scripts/changelog.mjs security "projects/$PROJECT" "$VERSION" ${1:+--ref "$1"})
}

check_registry_notes_cli() {
    local help
    help=$(start-cli registry os version add --help) || return
    if ! grep -Fq -- '<RELEASE_NOTES_OR_JSON>' <<< "$help" || grep -Fq -- '<HEADLINE>' <<< "$help"; then
        >&2 echo "  ✗ start-cli lacks headline-free LocaleString release notes; update it before publishing registry notes."
        return 1
    fi
}

refresh_registry_notes() {
    local registry=$1 range payload notes hash security metadata_args=()
    payload=$(registry_notes) || return
    check_registry_notes_cli || return
    notes=$(jq -r '.releaseNotes' <<< "$payload")
    load_registry_index "$registry"
    range=$(jq -r --arg v "$VERSION" '.versions[$v].sourceVersion // empty' <<< "$_INDEX_JSON")
    if [ -z "$range" ]; then
        >&2 echo "  ✗ ${registry} has no ${VERSION} entry to carry release notes"
        return 1
    fi
    if [ "$KIND" = os ]; then
        hash=$(jq -r --arg v "$VERSION" '.versions[$v].gitHash // empty' <<< "$_INDEX_JSON")
        security=$(release_security "${hash:-${NOTES_REF:-}}") || return
        if [ -n "$hash" ]; then metadata_args+=(--git-hash "$hash" --expected-git-hash "$hash"); fi
        if [ "$security" = true ]; then metadata_args+=(--security); fi
    fi
    echo "Setting ${VERSION} release notes on ${registry}..."
    start-cli --registry="$registry" registry os version add \
        "${metadata_args[@]}" \
        "$VERSION" "$notes" "$range"
    _INDEX_REGISTRY=""
}

# The signed blake3 commitment of an indexed asset, as hex (b3sum's output
# format): <registry> <slot> <platform>. Empty if the asset is not indexed.
asset_commitment_b3() {
    load_registry_index "$1"
    local b64
    b64=$(jq -r --arg v "$VERSION" --arg s "$2" --arg p "$3" \
        '.versions[$v][$s][$p].commitment.hash // empty' <<< "$_INDEX_JSON")
    [ -n "$b64" ] || return 0
    # The index stores the hash unpadded-base64; base64 -d wants the padding.
    case $((${#b64} % 4)) in
        2) b64="${b64}==" ;;
        3) b64="${b64}=" ;;
    esac
    printf '%s' "$b64" | base64 -d | od -An -v -tx1 | tr -d ' \n'
}

parse_run_id() {
    local val="$1"
    if [[ "$val" =~ /actions/runs/([0-9]+) ]]; then
        echo "${BASH_REMATCH[1]}"
    else
        echo "$val"
    fi
}

# The commit the tag will point at ($COMMIT, default HEAD), as a full sha.
tag_commit_sha() { (cd "$REPO_ROOT" && git rev-parse --verify "${COMMIT:-HEAD}^{commit}"); }

# The commit the local tag names; fails without one, and under FORCE.
existing_tag_sha() {
    [ -z "${FORCE:-}" ] && git -C "$REPO_ROOT" rev-parse -q --verify "refs/tags/${TAG}^{commit}"
}

# The commit the release names: the existing tag's, otherwise tag_commit_sha.
release_commit_sha() { existing_tag_sha || tag_commit_sha; }

release_dir() { echo "$HOME/Downloads/${TAG//\//_}"; }

# Marker recording which commit the release dir's assets were built from.
gha_commit_file() { echo "$(release_dir)/.gha-commit"; }

ensure_release_dir() {
    local dir
    dir=$(release_dir)
    if [ "${CLEAN:-}" = "1" ]; then
        rm -rf "$dir"
    fi
    mkdir -p "$dir"
    cd "$dir"
}

enter_release_dir() {
    local dir
    dir=$(release_dir)
    if [ ! -d "$dir" ]; then
        >&2 echo "Release directory $dir does not exist. Run 'pull-gha' or 'pull' first."
        exit 1
    fi
    cd "$dir"
}

# List the CLI binaries in the (current) release dir, one per line.
cli_binaries() {
    local f
    for f in start-cli_*; do
        case "$f" in *.asc | *.deb) continue ;; esac
        [ -f "$f" ] && echo "$f"
    done
}

# List the .deb packages in the (current) release dir, one per line.
deb_files() {
    local f
    for f in *.deb; do [ -f "$f" ] && echo "$f"; done
}

# List every file the project ships (for signing / checksums), one per line.
release_files() {
    local f
    case "$KIND" in
        os) for f in *.iso *.img.gz *.squashfs; do [ -f "$f" ] && echo "$f"; done ;;
        cli) cli_binaries; deb_files ;;
        deb) deb_files ;;
        wrt) wrt_images; wrt_packages ;;
    esac
}

# List the StartWRT images in the (current) release dir, one per line.
wrt_images() {
    local f
    for f in *-sdcard.img.gz *-sysupgrade.img.gz; do [ -f "$f" ] && echo "$f"; done
}

# List the StartWRT OpenWrt packages in the (current) release dir, one per line.
wrt_packages() {
    local f
    for f in $STARTWRT_PACKAGE_ARTIFACTS; do
        if [ -f "$f" ]; then echo "$f"; fi
    done
}

resolve_gh_user() {
    GH_USER=${GH_USER:-$(gh api user -q .login 2>/dev/null || true)}
    if [ "${GH_USER,,}" = start9 ]; then
        >&2 echo "Error: GitHub user '$GH_USER' is reserved for Start9 signatures"
        exit 1
    fi
    GH_GPG_KEY=$(git -C "$REPO_ROOT" config user.signingkey 2>/dev/null || true)
    case "$(git -C "$REPO_ROOT" config gpg.format 2>/dev/null)" in
        '' | openpgp) ;;
        *) GH_GPG_KEY= ;;
    esac
    [ -z "$GH_GPG_KEY" ] || gpg --list-secret-keys "$GH_GPG_KEY" >/dev/null 2>&1 || GH_GPG_KEY=
}

require_kind() {
    local ok
    for ok in "$@"; do
        [ "$KIND" = "$ok" ] && return 0
    done
    >&2 echo "Subcommand '$SUBCOMMAND' does not apply to $PROJECT (kind: $KIND)."
    exit 2
}

# Download this project's per-arch debs from a GitHub Actions run into the cwd.
# Download this project's debs for the commit being tagged from the alpha suite.
#
# Selection is by the Git-Hash control field (written by debian/build.sh), which
# dpkg-scanpackages carries into the Packages index — so the build is identified
# and verified before a byte is downloaded. Version alone would not do: every
# master build of a version publishes under the same Version, and the apt pool
# holds exactly one deb per package/arch, so `alpha` always carries the newest
# master build of that version and nothing older.
#
# A mismatch therefore means master moved past the commit being tagged. That is
# a real stop, not a nuisance: releasing then would ship bytes no one soaked.
# Cut the release from an up-to-date master, or fall back to `pull-gha` for a
# repair.
# Verify the alpha suite's signed Release and return a verified Packages file
# for one architecture. Alpha is signed with the CI key precisely so its
# consumers can verify it, and a releaser promoting into stable is one: reading
# the index over plain HTTPS would let anyone able to write the bucket (without
# holding the signing key) get bytes stable-signed by the releaser.
# macOS ships shasum, not coreutils' sha256sum — same as checksum_block, which
# has carried this fallback all along. Prints the bare hash.
sha256_of() {
    if command -v sha256sum > /dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

verify_alpha_release() {
    local keyring="$1" tmp="$2"
    curl -fsSL "${APT_NO_CACHE[@]}" "${APT_BASE_URL}/dists/${APT_ALPHA_SUITE}/InRelease" -o "$tmp/InRelease"
    if ! "$REPO_ROOT/debian/verify-release.sh" "$keyring" "$tmp/InRelease" "$tmp/Release" 2> "$tmp/gpg.err"; then
        >&2 echo "  ✗ the ${APT_ALPHA_SUITE} InRelease is not signed by the key in ${keyring}"
        >&2 sed 's/^/    /' "$tmp/gpg.err"
        return 1
    fi

    # No freshness bound is enforced here, deliberately. A signature proves
    # authenticity and not recency, so replaying older signed metadata is
    # possible for anyone who can write the bucket — but the defence against
    # promoting the wrong build is that the operator is told which commit is
    # being tagged (resolve_artifact_commit prints it, and a replay shows up as an
    # unexpectedly old hash), not metadata that expires on a timer unrelated to
    # this project's release cadence.
}

verify_alpha_packages() {
    local tmp="$1" darch="$2" rel_path idx_sha got
    rel_path="${APT_COMPONENT}/binary-${darch}/Packages"
    idx_sha=$(awk -v p="$rel_path" '
        /^SHA256:/ { in_sha = 1; next }
        /^[^ ]/    { in_sha = 0 }
        in_sha && $3 == p { print $1; exit }
    ' "$tmp/Release")
    if [ -z "$idx_sha" ]; then
        >&2 echo "  ✗ the signed Release does not list ${rel_path}"
        return 1
    fi
    curl -fsSL "${APT_NO_CACHE[@]}" "${APT_BASE_URL}/dists/${APT_ALPHA_SUITE}/${rel_path}" -o "$tmp/Packages.${darch}"
    got=$(sha256_of "$tmp/Packages.${darch}")
    if [ "$got" != "$idx_sha" ]; then
        >&2 echo "  ✗ ${rel_path} does not match the hash the signed Release commits to"
        return 1
    fi
}

# Print "<git-hash>\t<sha256>\t<filename>" for this project's deb in a verified
# Packages file. Emitted at the stanza boundary rather than on a particular
# field: the index guarantees no order, and Git-Hash follows Filename in practice.
alpha_stanza() {
    local entry
    entry=$(awk -v pkg="$PROJECT" -v ver="$VERSION" '
        function flush() {
            if (p == pkg && index(v, ver) > 0 && f != "") print h "\t" s "\t" f
            p = ""; v = ""; h = ""; s = ""; f = ""
        }
        /^$/         { flush(); next }
        /^Package:/  { p = $2 }
        /^Version:/  { v = $2 }
        /^Git-Hash:/ { h = $2 }
        /^SHA256:/   { s = $2 }
        /^Filename:/ { f = $2 }
        END { flush() }
    ' "$1")
    # First line taken in the shell rather than piped through `head -1`, which
    # would close the pipe early and take SIGPIPE under `pipefail`.
    echo "${entry%%$'\n'*}"
}

# Verify the alpha suite and collect this project's debs for every architecture.
# Populates ALPHA_COMMIT / ALPHA_SHAS / ALPHA_FILES and leaves the verified
# metadata in ALPHA_TMP, which the caller removes.
#
# One function so every consumer gets the same guarantees: `alpha-commit` used to
# read a single arch and accept a missing Git-Hash, so it could print a commit
# that `pull-alpha` then refused.
alpha_collect() {
    local keyring arch darch stanza h
    keyring="$REPO_ROOT/apt/start9-alpha.gpg"
    if [ ! -f "$keyring" ]; then
        >&2 echo "Cannot verify the ${APT_ALPHA_SUITE} suite: ${keyring} is missing."
        return 1
    fi
    ALPHA_TMP=$(mktemp -d)
    declare -gA ALPHA_SHAS=() ALPHA_FILES=()
    ALPHA_COMMIT=""

    verify_alpha_release "$keyring" "$ALPHA_TMP" || return 1

    for arch in $DEB_ARCHES; do
        darch=$(deb_arch "$arch")
        verify_alpha_packages "$ALPHA_TMP" "$darch" || return 1
        stanza=$(alpha_stanza "$ALPHA_TMP/Packages.${darch}")
        if [ -z "$stanza" ]; then
            >&2 echo "  ✗ ${darch}: no ${PROJECT} ${VERSION} deb in the ${APT_ALPHA_SUITE} suite"
            return 1
        fi
        h=${stanza%%$'\t'*}
        stanza=${stanza#*$'\t'}
        ALPHA_SHAS[$arch]=${stanza%%$'\t'*}
        ALPHA_FILES[$arch]=${stanza#*$'\t'}

        if [ -z "$h" ]; then
            >&2 echo "  ✗ ${arch}: this deb predates the Git-Hash control field — use 'pull-gha'"
            return 1
        fi
        # Every arch must come from one build: a half-published suite would
        # otherwise ship a release assembled from two different commits.
        if [ -z "$ALPHA_COMMIT" ]; then
            ALPHA_COMMIT=$h
        elif [ "$h" != "$ALPHA_COMMIT" ]; then
            >&2 echo "  ✗ ${APT_ALPHA_SUITE} holds different commits per architecture (${ALPHA_COMMIT} vs ${h})."
            >&2 echo "    Wait for the build to finish publishing every arch, or use 'pull-gha'."
            return 1
        fi
    done
}

resolve_artifact_commit() {
    local build_hash="$1" source="$2" tag_sha behind
    tag_sha=$(tag_commit_sha)
    [ "$build_hash" != "$tag_sha" ] || return 0

    if [ -n "${COMMIT:-}" ]; then
        >&2 echo "  ✗ ${source} holds a build of ${build_hash}, but COMMIT=${COMMIT} is ${tag_sha}."
        >&2 echo "    The tag has to point at the commit that produced the artifacts. Drop COMMIT"
        >&2 echo "    to take that build's, or use 'pull-gha' with the run that built ${tag_sha}."
        return 1
    fi

    if ! (cd "$REPO_ROOT" && git rev-parse --verify --quiet "${build_hash}^{commit}" > /dev/null); then
        >&2 echo "  ✗ ${source} holds a build of ${build_hash}, which is not in this repository."
        >&2 echo "    git fetch origin, then re-run."
        return 1
    fi
    if ! (cd "$REPO_ROOT" && git merge-base --is-ancestor "$build_hash" HEAD); then
        >&2 echo "  ✗ ${source} holds a build of ${build_hash}, which is not an ancestor of HEAD."
        >&2 echo "    That build did not come from the branch you are releasing. Check out the"
        >&2 echo "    branch that contains it, or use 'pull-gha'."
        return 1
    fi

    behind=$(cd "$REPO_ROOT" && git rev-list --count "${build_hash}..HEAD")
    COMMIT="$build_hash"
    echo "  Tagging ${build_hash}, the commit ${source} built — HEAD is ${behind} commit(s) further on."
    echo "  (${PROJECT}'s workflow is path-filtered, so master advances without rebuilding it.)"
    echo "  To work from that tree: git checkout ${build_hash}"
}

compiled_metadata_matches() {
    local current tagged
    current=$(cd "$REPO_ROOT" && node scripts/changelog.mjs "$1" "projects/$PROJECT" "$VERSION") || return
    tagged=$(cd "$REPO_ROOT" && node scripts/changelog.mjs "$1" "projects/$PROJECT" "$VERSION" --ref "$2") || return
    [ "$current" = "$tagged" ]
}

assert_metadata_matches_adopted() {
    local adopted warnings untracked
    adopted=$(tag_commit_sha)
    if ! compiled_metadata_matches render "$adopted"; then
        >&2 echo "  ✗ projects/${PROJECT}/changelog differs between the working tree and the"
        >&2 echo "    commit being tagged (${adopted}). Generated release metadata would not match the tag."
        >&2 echo
        >&2 echo "      git checkout ${adopted}"
        >&2 echo "      ./scripts/manage-release.sh release ${PROJECT}"
        return 1
    fi
    warnings="projects/${PROJECT}/release-notes/${VERSION}*.pre-update.md"
    untracked=$(cd "$REPO_ROOT" && git ls-files --others --exclude-standard -- "$warnings")
    if [ -z "$untracked" ] && (cd "$REPO_ROOT" && git diff --quiet "$adopted" -- "$warnings"); then return 0; fi
    if [ -n "${UNCOMMITTED_NOTES:-}" ]; then
        >&2 echo "  ! pre-update warnings differ from ${adopted}; releasing them anyway (UNCOMMITTED_NOTES)"
        return 0
    fi
    >&2 echo "  ✗ pre-update warnings differ between the working tree and the commit being tagged (${adopted})."
    >&2 echo
    >&2 echo "      git checkout ${adopted}"
    >&2 echo "      ./scripts/manage-release.sh release ${PROJECT}"
    return 1
}

# Clear every payload this staging path produces, both halves. Clearing only the
# debs left the reverse partial set possible: binaries from a failed cli download
# sitting beside a fresh marker, or a previous attempt's debs beside new
# binaries. The marker is written by the caller before either half is fetched.
clear_alpha_staging() {
    rm -f ./*.deb
    [ "$KIND" != cli ] || rm -f ./start-cli_*
}

promote_alpha_debs() {
    local want arch darch base got
    want=$(tag_commit_sha)
    echo "Promoting ${PROJECT} debs from the ${APT_ALPHA_SUITE} suite (commit ${want})..."

    for arch in $DEB_ARCHES; do
        darch=$(deb_arch "$arch")
        base=$(basename "${ALPHA_FILES[$arch]}")
        echo "  ${arch}: ${base}"
        curl -fsSL "${APT_NO_CACHE[@]}" "${APT_BASE_URL}/${ALPHA_FILES[$arch]}" -o "$ALPHA_TMP/$base"
        # The pool key is stable across builds, so without this an alpha
        # republish between the index read and this download would swap the
        # bytes after the commit check had already passed.
        got=$(sha256_of "$ALPHA_TMP/$base")
        if [ "$got" != "${ALPHA_SHAS[$arch]}" ]; then
            >&2 echo "  ✗ ${darch}: ${base} does not match the hash the signed index commits to"
            >&2 echo "    (the suite was republished mid-promotion, or the object was tampered with)"
            return 1
        fi
    done

    mv "$ALPHA_TMP"/*.deb .
}

pull_gha_debs() {
    local arch
    for arch in $DEB_ARCHES; do
        echo "  ${PROJECT}-*_${arch}.deb"
        "$SCRIPT_DIR/gha-artifact-download.sh" "$REPO" "$RUN_ID" "${PROJECT}-*_${arch}.deb" "$(pwd)"
    done
}

# The pool path of this version's deb in the stable suite. Empty if unpublished.
apt_filename() {
    local idx
    idx="${APT_BASE_URL}/dists/${APT_SUITE}/${APT_COMPONENT}/binary-$(deb_arch "$1")/Packages"
    curl -fsSL "${APT_NO_CACHE[@]}" "$idx" 2>/dev/null | awk -v pkg="$PROJECT" -v ver="$VERSION" '
        /^$/ { p=""; v="" }
        /^Package:/ { p=$2 }
        /^Version:/ { v=$2 }
        /^Filename:/ { if (p==pkg && index(v, ver) > 0) print $2 }
    ' | head -1 || true
}

# Download this project's released debs from the apt repository into the cwd.
pull_apt_debs() {
    local arch filename
    for arch in $DEB_ARCHES; do
        filename=$(apt_filename "$arch")
        if [ -n "$filename" ]; then
            echo "  ${arch}: ${filename}"
            curl -fsSL "${APT_NO_CACHE[@]}" "${APT_BASE_URL}/${filename}" -o "$(basename "$filename")"
        else
            >&2 echo "  ! no ${PROJECT} ${arch} deb for ${VERSION} in apt repo"
        fi
    done
}

# Publish the debs in the cwd to the apt repository and the GitHub release.
publish_debs() {
    local files file
    mapfile -t files < <(deb_files)
    if [ ${#files[@]} -eq 0 ]; then
        >&2 echo "No .deb files in $(release_dir)"
        return 1
    fi
    echo "Publishing ${PROJECT} debs to the apt repository..."
    "$REPO_ROOT/debian/publish.sh" "${files[@]}"
    echo "Uploading ${PROJECT} debs to GitHub release ${TAG}..."
    for file in "${files[@]}"; do
        gh release upload -R "$REPO" "$TAG" "$file" --clobber
    done
}

# The `release` steps for this kind, in order.
release_steps() {
    case "$KIND" in
        # create-gh-release drafts the release with the edited notes before the
        # tag exists: tag CI archives the notes from that draft.
        os) echo pre-check pull create-gh-release tag publish-gh-release index sign ;;
        # Promote the debs CI published to alpha rather than rebuilding
        # trust from a CI run: what testers have been running is what ships.
        # (start-cli's per-triple binaries still come from the run — they are
        # published only as release assets, so there is no channel to promote
        # them from. Both halves are pinned to the tagged commit.)
        cli | deb) echo pre-check pull-alpha create-gh-release tag publish-gh-release push sign ;;
        # Publish the release before push: everything idempotent runs ahead of
        # the one irreversible step (npm publish can't be re-run for a version).
        npm) echo pre-check create-gh-release tag publish-gh-release push ;;
        # CI (start-wrt.yaml `deploy`) uploaded the images to S3 and
        # registered + indexed them into the source (beta) registry, where
        # beta routers soaked the version — so there's no push here. Pull
        # the registered images (signature-verified) to build the release
        # notes + sign them, tag, cut the GitHub release, and `index`
        # promotes them from source into production. `feed` publishes the
        # packages to the stable apk feed.
        wrt) echo pre-check pull create-gh-release tag publish-gh-release index feed sign ;;
    esac
}

# The `release` steps whose output is already published, keyed by step name.
declare -A DONE=()
# The commit origin's release tag points at. Empty if untagged.
REMOTE_TAG_SHA=""

detect_progress() {
    local release uploaded assets="" arch triple published=1
    DONE=()
    REMOTE_TAG_SHA=$(git -C "$REPO_ROOT" ls-remote --tags origin "refs/tags/${TAG}" "refs/tags/${TAG}^{}" | awk 'END { print $1 }')
    [ -z "$REMOTE_TAG_SHA" ] || DONE[tag]=1

    if release=$(gh release view -R "$REPO" "$TAG" --json assets,isDraft,isPrerelease,body 2>/dev/null); then
        uploaded=$(release_with_uploaded_assets <<< "$release")
        assets=$(jq -r '.assets[].name' <<< "$uploaded")
        local packages_ready=true
        if [ "$KIND" = wrt ]; then
            local sha expected
            sha=$(release_commit_sha) || return
            expected=$(wrt_expected_packages "$sha") || return
            wrt_release_packages_complete "$expected" "$release" "$assets" || packages_ready=false
        fi
        if [ "$packages_ready" = true ] && jq -e --arg summary "$CHANGELOG_SUMMARY" --arg notes "$NOTES_ASSET" --argjson prerelease "${PRERELEASE:-0}" '
            ($prerelease != 1 or .isPrerelease == true) and
            any(.assets[]; .name == "CHANGELOG.md") and
            any(.assets[]; .name == $notes) and
            (.body | contains($summary))
        ' <<< "$uploaded" >/dev/null; then
            DONE[create-gh-release]=1
            if [ "$(jq -r .isDraft <<< "$release")" = false ]; then DONE[publish-gh-release]=1; fi
        fi
        if { [ "$KIND" != wrt ] || [ -n "${DONE[create-gh-release]:-}" ]; } \
            && grep -qxF signatures.tar.gz <<< "$assets"; then
            DONE[sign]=1
        fi
    fi

    case "$KIND" in
        os)
            if [ "${PRERELEASE:-}" != 1 ] && [ -z "$(missing_registry_assets "$STARTOS_TARGET_REGISTRY")" ]; then
                load_registry_index "$STARTOS_TARGET_REGISTRY"
                if [ "$(jq -r --arg v "$VERSION" '.versions[$v].gitHash // empty' <<< "$_INDEX_JSON")" = "$(tag_commit_sha)" ]; then
                    DONE[index]=1
                fi
            fi
            ;;
        wrt)
            [ -n "$(missing_registry_assets "$STARTWRT_TARGET_REGISTRY")" ] || DONE[index]=1
            if wrt_feed_published; then DONE[feed]=1; fi
            ;;
        cli | deb)
            for arch in $DEB_ARCHES; do
                if [ -z "$(apt_filename "$arch")" ] \
                    || ! grep -qxF "${PROJECT}_${VERSION}_$(deb_arch "$arch").deb" <<< "${assets:-}"; then
                    published=
                fi
            done
            if [ "$KIND" = cli ]; then
                for triple in $CLI_TRIPLES; do
                    grep -qxF "start-cli_$(cli_asset_name "$triple")" <<< "${assets:-}" || published=
                done
            fi
            [ -z "$published" ] || DONE[push]=1
            ;;
        npm)
            [ -z "$(npm view "${SDK_NPM_PACKAGE}@${VERSION}" version 2>/dev/null || true)" ] || DONE[push]=1
            ;;
    esac
}

# Report a failed "already released" guard. With FORCE=1 it's tolerated (returns
# success) so an idempotent step can be re-run — S3 put -P, gh release --clobber,
# registry re-index, apt re-publish all overwrite in place. Non-idempotent steps
# (npm publish, which can't republish a version) must NOT use this.
release_guard() {
    if [ "${FORCE:-}" = 1 ]; then
        >&2 echo "  ! ${1} (forced)"
        return 0
    fi
    >&2 echo "  ✗ ${1}"
    return 1
}

cmd_pre_check() {
    local errors=0
    echo "Pre-checking ${PROJECT} v${VERSION} (tag ${TAG})..."

    if check_changelog_version; then
        echo "  ✓ changelog fragments and version agree"
    else
        errors=1
    fi

    if (cd "$REPO_ROOT" && node scripts/changelog.mjs registry-notes "projects/$PROJECT" "$VERSION" > /dev/null); then
        echo "  ✓ release notes compile"
    else
        errors=1
    fi

    case "$KIND" in
        os | wrt) check_registry_notes_cli || errors=1 ;;
    esac

    if [ "${NO_TRANSLATE:-}" = 1 ]; then
        echo "  ! NO_TRANSLATE=1: release notes publish in English only"
    elif command -v claude >/dev/null; then
        echo "  ✓ claude CLI available to translate the release notes"
    else
        >&2 echo "  ✗ claude CLI not found; install Claude Code or set NO_TRANSLATE=1 to publish English notes only"
        errors=1
    fi

    # releases/latest can resolve to another product's release.
    if [ "$KIND" = os ]; then
        local docs_tag="${PROJECT}/v${VERSION}" docs_src total good
        docs_src="$REPO_ROOT/projects/start-os/docs/src"
        if grep -rqF "${REPO}/releases/latest" "$docs_src" 2>/dev/null; then
            >&2 echo "  ✗ start-os docs still link to releases/latest — pin to https://github.com/${REPO}/releases/tag/${docs_tag}"
            errors=1
        fi
        # `|| true`: zero grep matches must reach the ✗ report below, not trip
        # errexit via pipefail on the assignment.
        total=$(grep -rohF "${REPO}/releases/tag/" "$docs_src" 2>/dev/null | wc -l | tr -d ' ' || true)
        good=$(grep -rohF "${REPO}/releases/tag/${docs_tag}" "$docs_src" 2>/dev/null | wc -l | tr -d ' ' || true)
        if [ "$good" -eq 0 ]; then
            >&2 echo "  ✗ start-os docs link to no ${docs_tag} release — pin to https://github.com/${REPO}/releases/tag/${docs_tag}"
            errors=1
        elif [ "$total" -ne "$good" ]; then
            >&2 echo "  ✗ start-os docs pin a stale release link (expected releases/tag/${docs_tag}):"
            grep -rnF "${REPO}/releases/tag/" "$docs_src" 2>/dev/null | grep -vF "releases/tag/${docs_tag}" | sed 's/^/      /' >&2
            errors=1
        else
            echo "  ✓ start-os docs pin the release link to ${docs_tag}"
        fi

        # The crate manifest can't hold the OS version, so it carries a label
        # (0.4.0.1 -> 0.4.0-rev.1). Nothing reads it; a stale one just misleads.
        local expect_label crate_label
        case "$VERSION" in
            *.*.*.*) expect_label="${VERSION%.*}-rev.${VERSION##*.}" ;;
            *) expect_label="$VERSION" ;;
        esac
        crate_label=$(sed -nE '/^\[package\]/,/^\[/{s/^version *= *"([^"]+)".*/\1/p}' \
            "$REPO_ROOT/projects/start-os/Cargo.toml" | head -1)
        if [ "$crate_label" = "$expect_label" ]; then
            echo "  ✓ start-os crate label is ${expect_label}"
        else
            >&2 echo "  ✗ projects/start-os/Cargo.toml version must be ${expect_label} for OS ${VERSION} (found: ${crate_label:-none})"
            errors=1
        fi
    fi

    # 1c. The `s9pk init-package` template pins the SDK version authors scaffold
    # against; hold it at the version being released. The template ships no
    # package-lock.json — `init-package` runs `npm install`, so each scaffold
    # generates its own lock; a committed template lock is dead weight that only
    # rots out of sync with the pin. See start-sdk AGENTS.md and root AGENTS.md
    # "Coupled changes".
    if [ "$PROJECT" = start-sdk ]; then
        local tmpl tmpl_pin
        tmpl="$REPO_ROOT/projects/start-sdk/docs/package-template"
        tmpl_pin=$(jq -r '.dependencies["@start9labs/start-sdk"] // ""' "$tmpl/package.json" 2>/dev/null)
        if [ "$tmpl_pin" != "$VERSION" ]; then
            >&2 echo "  ✗ package-template pins @start9labs/start-sdk@${tmpl_pin:-<none>} — bump to ${VERSION} (make -C projects/start-sdk sync-template)"
            errors=1
        else
            echo "  ✓ package-template pins @start9labs/start-sdk@${VERSION}"
        fi
        if [ -e "$tmpl/package-lock.json" ]; then
            >&2 echo "  ✗ package-template must not commit package-lock.json (init-package regenerates it per scaffold; a committed one only rots out of sync with the SDK pin) — remove it"
            errors=1
        else
            echo "  ✓ package-template ships no package-lock.json"
        fi
    fi

    # 2. What of this release is already published. A partial release resumes
    # where it stopped; a complete one is refused unless forced.
    detect_progress
    local step done_steps="" todo=""
    for step in $(release_steps); do
        case "$step" in pre-check | pull | pull-alpha) continue ;; esac
        if [ -n "${DONE[$step]:-}" ]; then
            done_steps="${done_steps} ${step}"
        else
            todo="${todo} ${step}"
        fi
    done
    if [ -z "$done_steps" ]; then
        echo "  ✓ nothing of ${TAG} is published yet"
    elif [ -z "$todo" ]; then
        release_guard "${TAG} is already fully released" || errors=1
    elif [ -n "${FORCE:-}" ]; then
        >&2 echo "  ! ${TAG} is partially released (${done_steps# }); FORCE re-runs every step"
    else
        echo "  ✓ ${TAG} is partially released: resuming at${todo} (done:${done_steps})"
    fi
    if [ "$KIND" = npm ] && [ -n "${DONE[push]:-}" ] && [ -n "${FORCE:-}" ]; then
        >&2 echo "  ✗ ${SDK_NPM_PACKAGE}@${VERSION} already published to npm (cannot republish)"
        errors=1
    fi
    if [ "$KIND" = wrt ] && { [ -z "${DONE[feed]:-}" ] || [ -n "${FORCE:-}" ]; }; then
        wrt_pre_check_feed || errors=1
    fi

    # A resume works from the commit origin's tag already names.
    if [ -n "${DONE[tag]:-}" ] && [ -n "$todo" ] && [ -z "${FORCE:-}" ]; then
        if [ -n "${COMMIT:-}" ] && [ "$(tag_commit_sha)" != "$REMOTE_TAG_SHA" ]; then
            >&2 echo "  ✗ COMMIT=${COMMIT} is not ${REMOTE_TAG_SHA}, the commit ${TAG} already points at on origin"
            errors=1
        elif ! git -C "$REPO_ROOT" cat-file -e "${REMOTE_TAG_SHA}^{commit}" 2>/dev/null; then
            >&2 echo "  ✗ ${TAG} points at ${REMOTE_TAG_SHA}, which is not in this repository — git fetch --tags origin"
            errors=1
        else
            COMMIT=$REMOTE_TAG_SHA
            assert_metadata_matches_adopted || errors=1
            if [ "$KIND" = npm ] && [ -z "${DONE[push]:-}" ] \
                && ! git -C "$REPO_ROOT" diff --quiet "$REMOTE_TAG_SHA" HEAD; then
                >&2 echo "  ✗ HEAD differs from ${TAG} (${REMOTE_TAG_SHA}); npm publishes the working tree — git checkout ${REMOTE_TAG_SHA}"
                errors=1
            fi
        fi
    fi

    # 3. Preconditions for the release steps: everything the pipeline needs must
    # already be in place, so a release doesn't fail halfway through.
    case "$KIND" in
        os)
            # `release` pulls the images from the source registry and promotes
            # them into prod, so every expected asset must already be in source.
            local missing
            load_registry_index "$STARTOS_SOURCE_REGISTRY"
            if ! jq -e --arg v "$VERSION" '.versions[$v]' <<< "$_INDEX_JSON" >/dev/null 2>&1; then
                >&2 echo "  ✗ OS ${VERSION} not in source registry ${STARTOS_SOURCE_REGISTRY} — promote it there first"
                errors=1
            else
                missing=$(missing_registry_assets "$STARTOS_SOURCE_REGISTRY")
                if [ -n "$missing" ]; then
                    >&2 echo "  ✗ source registry is missing OS assets:${missing}"
                    errors=1
                else
                    echo "  ✓ source registry has all ${VERSION} images"
                fi
            fi
            # promoting re-signs registry commitments with the developer key;
            # start-cli reads id.key.pem (auto-migrating a legacy developer.key.pem).
            if [ -f "$HOME/.startos/id.key.pem" ] || [ -f "$HOME/.startos/developer.key.pem" ]; then
                echo "  ✓ developer key present"
            else
                >&2 echo "  ✗ ~/.startos/id.key.pem missing (needed to promote to the registry)"
                errors=1
            fi
            ;;
        npm)
            if npm whoami >/dev/null 2>&1; then
                echo "  ✓ npm authenticated ($(npm whoami 2>/dev/null))"
            else
                >&2 echo "  ✗ not logged in to npm (run: npm login)"
                errors=1
            fi
            ;;
        wrt)
            # `release` pulls the images from the source (beta) registry and
            # promotes them into production, so both assets must already be
            # registered there (the CI deploy does that; `register` is the
            # manual fallback).
            local wrt_missing
            load_registry_index "$STARTWRT_SOURCE_REGISTRY"
            if ! jq -e --arg v "$VERSION" '.versions[$v]' <<< "$_INDEX_JSON" >/dev/null 2>&1; then
                >&2 echo "  ✗ StartWRT ${VERSION} not in source registry ${STARTWRT_SOURCE_REGISTRY} — run the start-wrt deploy workflow (or 'register') first"
                errors=1
            else
                wrt_missing=$(missing_registry_assets "$STARTWRT_SOURCE_REGISTRY")
                if [ -n "$wrt_missing" ]; then
                    >&2 echo "  ✗ source registry is missing StartWRT assets:${wrt_missing}"
                    errors=1
                else
                    echo "  ✓ source registry has both ${VERSION} images"
                fi
            fi
            # promoting re-signs registry commitments with the developer key;
            # start-cli reads id.key.pem (auto-migrating a legacy developer.key.pem).
            if [ -f "$HOME/.startos/id.key.pem" ] || [ -f "$HOME/.startos/developer.key.pem" ]; then
                echo "  ✓ developer key present"
            else
                >&2 echo "  ✗ ~/.startos/id.key.pem missing (needed to promote to the registry)"
                errors=1
            fi
            ;;
    esac

    # gh is needed by every release to create the GitHub release (plus the asset
    # upload, sign, and apt Release signature for os/cli/deb/wrt).
    if gh auth status >/dev/null 2>&1; then
        echo "  ✓ gh authenticated"
    else
        >&2 echo "  ✗ gh not authenticated (run: gh auth login)"
        errors=1
    fi
    if [ "$KIND" != npm ] && [ -z "${REUSED_OS_RELEASE:-}" ]; then
        if start9_signature - /dev/null <<< 'Start9 release signing pre-check'; then
            echo "  ✓ Start9 signing key ${START9_GPG_KEY} can sign release assets"
        else
            >&2 echo "  ✗ Start9 signing key ${START9_GPG_KEY} cannot sign release assets"
            errors=1
        fi
        if command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1; then
            echo "  ✓ sha-256 tool available"
        else
            >&2 echo "  ✗ neither sha256sum nor shasum installed (needed for release-notes checksums)"
            errors=1
        fi
        if command -v b3sum >/dev/null 2>&1; then
            echo "  ✓ b3sum available"
        else
            >&2 echo "  ✗ b3sum not installed (needed for release-notes checksums; brew/cargo install b3sum)"
            errors=1
        fi
    fi

    if { [ "$KIND" = cli ] || [ "$KIND" = deb ] || [ "$KIND" = os ]; } && [ -z "${REUSED_OS_RELEASE:-}" ]; then
        if command -v s3cmd >/dev/null 2>&1; then
            echo "  ✓ s3cmd available"
        else
            >&2 echo "  ✗ s3cmd not installed (needed to upload to S3/apt)"
            errors=1
        fi
        if [ -f "$HOME/.s3cfg" ] || { [ -n "${S3_ACCESS_KEY:-}" ] && [ -n "${S3_SECRET_KEY:-}" ]; }; then
            echo "  ✓ s3 credentials configured"
        else
            >&2 echo "  ! no ~/.s3cfg and S3_ACCESS_KEY/S3_SECRET_KEY unset — S3 upload may fail"
        fi
    fi

    if [ "$errors" -ne 0 ]; then
        >&2 echo "Pre-check failed."
        exit 1
    fi
    echo "Pre-check passed."
}

# Stages the release directory from a run for the expected commit.
resolve_gha_run() {
    local expected_sha=$1
    if [ -z "${RUN_ID:-}" ]; then
        read -rp "RUN_ID (GitHub Actions run for ${PROJECT}): " RUN_ID
    fi
    RUN_ID=$(parse_run_id "${RUN_ID:-}")
    if [ -z "$RUN_ID" ]; then
        >&2 echo "RUN_ID is required"
        exit 2
    fi

    RUN_SHA=$("$SCRIPT_DIR/gha-run-commit.sh" "$REPO" "$RUN_ID") || exit 1
    if [ "$RUN_SHA" != "$expected_sha" ]; then
        >&2 echo "Run ${RUN_ID} built commit ${RUN_SHA}, not the release commit ${expected_sha}."
        >&2 echo "Pass the run for commit ${expected_sha}."
        exit 1
    fi

    ensure_release_dir
    echo "$RUN_SHA" > "$(gha_commit_file)"
}

# The per-triple start-cli binaries. Unlike the debs these are published only as
# GitHub release assets, so there is no channel to promote them from and a
# release still needs the run that built the tagged commit.
pull_gha_cli_binaries() {
    local triple name
    for triple in $CLI_TRIPLES; do
        name=$(cli_asset_name "$triple")
        echo "  start-cli_${triple} -> start-cli_${name}"
        gh run download -R "$REPO" "$RUN_ID" -n "start-cli_${triple}" -D "$(pwd)"
        mv start-cli "start-cli_${name}"
    done
}

cmd_pull_gha() {
    require_kind os cli deb wrt

    resolve_gha_run "$(tag_commit_sha)"
    echo "Downloading ${PROJECT} artifacts from run ${RUN_ID} (commit ${RUN_SHA})..."

    case "$KIND" in
        os)
            for platform in $OS_PLATFORMS; do
                for ext in $(os_image_exts "$platform"); do
                    ext=$(os_image_file_ext "$ext")
                    echo "  startos-*_${platform}.${ext}"
                    "$SCRIPT_DIR/gha-artifact-download.sh" "$REPO" "$RUN_ID" "startos-*_${platform}.${ext}" "$(pwd)"
                done
            done
            ;;
        cli)
            pull_gha_cli_binaries
            pull_gha_debs
            ;;
        deb)
            pull_gha_debs
            ;;
        wrt)
            echo "  ${STARTWRT_BUILD_ARTIFACTS} (sdcard + sysupgrade)"
            "$SCRIPT_DIR/gha-artifact-download.sh" "$REPO" "$RUN_ID" "$STARTWRT_BUILD_ARTIFACTS" "$(pwd)"
            local expected
            expected=$(wrt_expected_packages "$RUN_SHA") || exit 1
            rm -f $STARTWRT_PACKAGE_ARTIFACTS
            if [ -n "$expected" ]; then
                if "$SCRIPT_DIR/gha-artifact-download.sh" "$REPO" "$RUN_ID" "$STARTWRT_PACKAGE_ARTIFACTS" "$(pwd)"; then
                    assert_wrt_packages "$expected"
                elif [ "$?" -ne 3 ]; then
                    exit 1
                fi
            fi
            ;;
    esac
}

# Stage a deb release from the alpha suite. For start-cli the per-triple
# binaries have no channel to come from, so the run that built the tagged commit
# is still needed for those — both halves are pinned to that commit, so mixing
# the two sources cannot mix builds.
# Print the commit alpha's current build of this project came from, so a tree
# can be put on it without hand-copying a hash out of an error message:
#   git checkout "$(./scripts/manage-release.sh alpha-commit start-tunnel)"
cmd_alpha_commit() {
    require_kind cli deb
    alpha_collect || { rm -rf "${ALPHA_TMP:-}"; exit 1; }
    echo "$ALPHA_COMMIT"
    rm -rf "$ALPHA_TMP"
}

cmd_pull_alpha() {
    require_kind cli deb
    ensure_release_dir

    # Adopt alpha's commit FIRST. For start-cli the per-triple binaries come from
    # a CI run, and resolving that run before adoption validated it against HEAD
    # while the debs (and the tag) ended up on alpha's older commit — binaries
    # from one commit, debs and tag from another, with the marker agreeing.
    alpha_collect || { rm -rf "${ALPHA_TMP:-}"; exit 1; }
    resolve_artifact_commit "$ALPHA_COMMIT" "$APT_ALPHA_SUITE" || { rm -rf "$ALPHA_TMP"; exit 1; }
    assert_metadata_matches_adopted || { rm -rf "$ALPHA_TMP"; exit 1; }

    # Marker and clear before either half is fetched, so a failure anywhere
    # leaves an empty staging dir rather than one half of a release beside a
    # marker that vouches for both. `push` then fails on the empty dir.
    tag_commit_sha > "$(gha_commit_file)"
    clear_alpha_staging

    if [ "$KIND" = cli ]; then
        # Resolved after adoption, so the run is validated against the commit
        # actually being tagged and both halves really are pinned to it.
        resolve_gha_run "$(tag_commit_sha)"
        echo "Downloading start-cli binaries from run ${RUN_ID} (commit ${RUN_SHA})..."
        pull_gha_cli_binaries
    fi

    promote_alpha_debs || { rm -rf "$ALPHA_TMP"; exit 1; }
    rm -rf "$ALPHA_TMP"
}

# Whether a local file is the asset a registry commits to: <file> <registry> <slot> <platform>.
matches_commitment() {
    [ -f "$1" ] && [ "$(b3sum --no-names "$1")" = "$(asset_commitment_b3 "$2" "$3" "$4")" ]
}

cmd_pull() {
    ensure_release_dir
    # Released assets replace any GHA-pulled ones; a pull of StartWRT packages records their commit again.
    rm -f "$(gha_commit_file)"
    echo "Downloading released ${PROJECT} v${VERSION} from its official location..."

    case "$KIND" in
        os)
            # start-cli names its output startos-<ver>_<platform>.<ext>, which
            # drops the commit hash the published basename carries. Land each
            # asset under its published name instead, so checksums and
            # signatures agree with what is actually on S3.
            local platform ext url published tmp stale expected=()
            load_registry_index "$STARTOS_SOURCE_REGISTRY"
            for platform in $OS_PLATFORMS; do
                for ext in $(os_image_exts "$platform"); do
                    url=$(asset_url "$STARTOS_SOURCE_REGISTRY" "$ext" "$platform")
                    if [ -z "$url" ]; then
                        >&2 echo "  (no '$ext' asset indexed for $platform, skipping)"
                        continue
                    fi
                    published=$(basename "$url")
                    expected+=("$published")
                    if matches_commitment "$published" "$STARTOS_SOURCE_REGISTRY" "$ext" "$platform"; then
                        echo "  ${ext} ${platform} -> ${published} (already here)"
                    else
                        echo "  ${ext} ${platform} -> ${published}"
                        tmp=$(mktemp -d "$(pwd)/.get-${platform}-${ext}.XXXXXX")
                        start-cli --registry="$STARTOS_SOURCE_REGISTRY" registry os asset get "$ext" "$VERSION" "$platform" -d "$tmp"
                        mv -f "$tmp"/* "$published"
                        rmdir "$tmp"
                    fi
                done
            done
            # Everything the notes hash and sign must be named for the S3 object
            # it links. Anything else the dir has collected — a pull from before
            # assets were renamed to their published basename, or another build
            # of the same version — would be hashed under a name that is on no
            # URL we publish.
            stale=$(comm -23 <(release_files | sort -u) <(printf '%s\n' "${expected[@]}" | sort -u))
            if [ -n "$stale" ]; then
                >&2 echo "  ! not published ${VERSION} assets, but release_files would still hash and sign them — re-run with CLEAN=1 to drop them:"
                printf '%s\n' "$stale" | sed 's/^/      /' >&2
            fi
            ;;
        cli)
            gh release download -R "$REPO" "$TAG" -p 'start-cli_*' -D "$(pwd)" --clobber
            pull_apt_debs
            ;;
        deb)
            pull_apt_debs
            ;;
        npm)
            npm pack "${SDK_NPM_PACKAGE}@${VERSION}"
            ;;
        wrt)
            # Pull from the source (beta) registry — at release time the
            # version is not yet promoted into production. `registry os asset
            # get` verifies the ed25519 registry signature + blake3 commitment
            # as it streams. start-cli names its output
            # startos-<ver>_<platform>.<ext>, so move each into place under its
            # published basename (the basename of the indexed URL) to match
            # release_files().
            local slot url published tmp build builds="" sha expected
            sha=$(release_commit_sha)
            expected=$(wrt_expected_packages "$sha") || exit 1
            load_registry_index "$STARTWRT_SOURCE_REGISTRY"
            if [ -n "$expected" ]; then
                for slot in img squashfs; do
                    url=$(asset_url "$STARTWRT_SOURCE_REGISTRY" "$slot" "$STARTWRT_PLATFORM")
                    [ -n "$url" ] || continue
                    build=$(wrt_build_hash "$(basename "$url")")
                    if [ -z "$build" ]; then
                        >&2 echo "  ✗ The registered '$slot' asset ($(basename "$url")) names no build commit."
                        exit 1
                    fi
                    case " $builds " in *" $build "*) ;; *) builds="${builds:+$builds }$build" ;; esac
                done
            fi
            # Stage the packages before the images when CLEAN resets the release directory.
            pull_wrt_packages "$builds" "$sha" "$expected"
            for slot in img squashfs; do
                url=$(asset_url "$STARTWRT_SOURCE_REGISTRY" "$slot" "$STARTWRT_PLATFORM")
                if [ -z "$url" ]; then
                    >&2 echo "  (no '$slot' asset indexed for v$VERSION, skipping)"
                    continue
                fi
                published=$(basename "$url")
                if matches_commitment "$published" "$STARTWRT_SOURCE_REGISTRY" "$slot" "$STARTWRT_PLATFORM"; then
                    echo "  ${slot} -> ${published} (already here)"
                    continue
                fi
                echo "  ${slot} -> ${published}"
                tmp=$(mktemp -d "$(pwd)/.get-$slot.XXXXXX")
                start-cli --registry="$STARTWRT_SOURCE_REGISTRY" registry os asset get "$slot" "$VERSION" "$STARTWRT_PLATFORM" -d "$tmp"
                mv -f "$tmp"/* "$published"
                rmdir "$tmp"
            done
            ;;
    esac
}

# The commit hash a published StartWRT asset name carries: startwrt-<version>-<hash>_<rest>.
# Prints nothing for any other name.
wrt_build_hash() {
    local name=${1#"startwrt-${VERSION}-"} hash
    hash=${name%%_*}
    if [ "$name" != "$1" ] && [ "$hash" != "$name" ] && [[ $hash =~ ^[0-9a-f]{7,40}$ ]]; then
        echo "$hash"
    fi
}

# Empty for commits before APK packaging.
wrt_package_arches() {
    local mk arches
    if ! mk=$(git -C "$REPO_ROOT" show "$1:projects/start-wrt/build.mk"); then
        >&2 echo "  ✗ Cannot read projects/start-wrt/build.mk at $1."
        return 1
    fi
    arches=$(sed -nE 's/^STARTWRT_APK_ARCHES[[:space:]]*:=[[:space:]]*//p' <<< "$mk")
    if [ -z "$arches" ] && grep -q '^start-wrt-apk:' <<< "$mk"; then
        >&2 echo "  ✗ projects/start-wrt/build.mk at $1 builds packages but has no 'STARTWRT_APK_ARCHES :=' line listing them."
        return 1
    fi
    echo "$arches"
}

wrt_package_prefix() { printf 'startwrt-%s-%.7s_' "$VERSION" "$1"; }

wrt_expected_packages() {
    local sha=$1 arches prefix arch
    local -a labels
    arches=$(wrt_package_arches "$sha") || return
    prefix=$(wrt_package_prefix "$sha")
    read -r -a labels <<< "$arches"
    for arch in "${labels[@]}"; do printf '%s%s.apk\n' "$prefix" "$arch"; done
}

wrt_filter_packages() {
    local name
    while IFS= read -r name; do
        if [[ $name == $STARTWRT_PACKAGE_ARTIFACTS ]]; then echo "$name"; fi
    done
}

asset_names_difference() {
    comm -23 <(printf '%s' "$1" | sort -u) <(printf '%s' "$2" | sort -u)
}

# A StartWRT draft needs its exact APK set fully uploaded.
wrt_release_packages_complete() {
    local expected=$1 release=$2 uploaded_names=$3 apks
    apks=$(jq -r '.assets[].name' <<< "$release" | wrt_filter_packages) || return
    [ -z "$(asset_names_difference "$expected" "$uploaded_names")" ] \
        && [ -z "$(asset_names_difference "$apks" "$expected")" ]
}

assert_wrt_packages() {
    local expected=$1 present missing extra
    present=$(wrt_packages)
    missing=$(asset_names_difference "$expected" "$present")
    extra=$(asset_names_difference "$present" "$expected")
    if [ -n "$missing$extra" ]; then
        >&2 echo "  ✗ The StartWRT OpenWrt packages in $(pwd) are not the release's set."
        [ -z "$missing" ] || >&2 printf '    missing %s\n' $missing
        [ -z "$extra" ] || >&2 printf '    unexpected %s\n' $extra
        exit 1
    fi
}

# The GitHub release supplies uploaded packages; an incomplete set falls back to CI.
pull_wrt_packages() {
    local build=$1 sha=$2 expected=$3 release uploaded='' name
    rm -f $STARTWRT_PACKAGE_ARTIFACTS
    [ -n "$expected" ] || return 0
    case "$build" in
        "" | *" "*)
            >&2 echo "  ✗ The registered StartWRT images name ${build:-no build commit}; the packages must come from one build."
            exit 1
            ;;
    esac
    if [ "${sha#"$build"}" = "$sha" ]; then
        >&2 echo "  ✗ The registered StartWRT images were built from ${build}, but ${TAG} names commit ${sha}."
        >&2 echo "    Fetch the tag (git fetch --tags origin), or set COMMIT to the commit that built them."
        exit 1
    fi
    if release=$(gh release view -R "$REPO" "$TAG" --json assets 2>/dev/null); then
        uploaded=$(release_with_uploaded_assets <<< "$release" | jq -r '.assets[].name')
    fi
    if [ -z "$(asset_names_difference "$expected" "$uploaded")" ]; then
        echo "Downloading StartWRT OpenWrt packages from GitHub release ${TAG}..."
        while IFS= read -r name; do
            gh release download -R "$REPO" "$TAG" -p "$name" --clobber
        done <<< "$expected"
        echo "$sha" > "$(gha_commit_file)"
    else
        resolve_gha_run "$sha"
        echo "Downloading StartWRT OpenWrt packages from run ${RUN_ID} (commit ${RUN_SHA})..."
        "$SCRIPT_DIR/gha-artifact-download.sh" "$REPO" "$RUN_ID" "$(wrt_package_prefix "$sha")*.apk" "$(pwd)"
    fi
    assert_wrt_packages "$expected"
}

reconcile_wrt_release_packages() {
    local expected=$1 api_url release assets uploaded stale name digest uploads=()
    # Older gh releases omit asset digests from release view.
    api_url=$(gh release view -R "$REPO" "$TAG" --json apiUrl --jq .apiUrl)
    release=$(gh api "$api_url")
    assets=$(jq -r '.assets[].name' <<< "$release")
    uploaded=$(release_with_uploaded_assets <<< "$release")
    stale=$(asset_names_difference "$(wrt_filter_packages <<< "$assets")" "$expected")
    while IFS= read -r name; do
        [ -n "$name" ] || continue
        digest="sha256:$(sha256_of "$name")"
        if ! jq -e --arg name "$name" --arg digest "$digest" '
            any(.assets[]; .name == $name and .digest == $digest)
        ' <<< "$uploaded" >/dev/null; then
            uploads+=("$name")
        fi
    done <<< "$expected"
    [ -n "$stale" ] || [ "${#uploads[@]}" -gt 0 ] || return 0

    # Retire published signatures before changing APKs.
    if grep -qxF signatures.tar.gz <<< "$assets"; then
        gh release delete-asset -R "$REPO" "$TAG" signatures.tar.gz -y
    fi
    while IFS= read -r name; do
        [ -n "$name" ] || continue
        echo "Removing stale package ${name} from GitHub release ${TAG}..."
        gh release delete-asset -R "$REPO" "$TAG" "$name" -y
    done <<< "$stale"
    if [ "${#uploads[@]}" -gt 0 ]; then
        echo "Uploading StartWRT OpenWrt packages to GitHub release ${TAG}..."
        gh release upload -R "$REPO" "$TAG" "${uploads[@]}" --clobber
    fi
}

cmd_tag() {
    if [ "$KIND" = os ]; then resolve_os_commit; fi
    assert_metadata_matches_adopted
    check_changelog_version
    local commit="${COMMIT:-HEAD}" tag_sha pulled_sha
    tag_sha=$(tag_commit_sha)
    # Refuse to tag a commit other than the one the pulled GHA assets were built from.
    if [ -f "$(gha_commit_file)" ]; then
        pulled_sha=$(cat "$(gha_commit_file)")
        if [ "$pulled_sha" != "$tag_sha" ]; then
            >&2 echo "Release dir assets were built from commit ${pulled_sha},"
            >&2 echo "but tag ${TAG} would be cut at ${commit} (${tag_sha})."
            >&2 echo "Re-run pull-gha with the matching run, or set COMMIT=${pulled_sha}."
            exit 1
        fi
    fi
    if [ -n "$(cd "$REPO_ROOT" && git status --porcelain)" ]; then
        >&2 echo "Warning: working tree is dirty; tagging ${commit} anyway."
    fi
    echo "Tagging ${TAG} at ${commit} (${tag_sha})..."
    if [ -n "${FORCE:-}" ] || [ "$(git -C "$REPO_ROOT" rev-parse -q --verify "refs/tags/${TAG}^{commit}")" != "$tag_sha" ]; then
        git -C "$REPO_ROOT" tag ${FORCE:+-f} "$TAG" "$commit"
    fi
    git -C "$REPO_ROOT" push origin ${FORCE:+-f} "refs/tags/${TAG}"
}

cmd_create_gh_release() (
    require_kind os cli deb npm wrt
    local changelog_dir notes_ref prerelease_args=() title_version="$VERSION" sha
    # Notes describe the tagged build, or the build FORCE will tag.
    if sha=$(existing_tag_sha); then
        if [ -n "${COMMIT:-}" ] && [ "$(tag_commit_sha)" != "$sha" ]; then
            >&2 echo "  ✗ COMMIT=${COMMIT} differs from the commit ${TAG} already names (${sha})."
            return 1
        fi
        COMMIT=$sha
    else
        if [ "$KIND" = os ]; then
            resolve_os_commit
        elif [ -z "${COMMIT:-}" ] && [ -f "$(gha_commit_file)" ]; then
            COMMIT=$(cat "$(gha_commit_file)")
        fi
        sha=$(tag_commit_sha)
    fi
    if [ "$KIND" != npm ] && [ -z "${REUSED_OS_RELEASE:-}" ]; then
        enter_release_dir
    fi
    local expected_apks
    if [ "$KIND" = wrt ]; then
        expected_apks=$(wrt_expected_packages "$sha") || return 1
        (assert_wrt_packages "$expected_apks") || {
            >&2 echo "    Run pull first."
            return 1
        }
    fi
    notes_ref=$sha
    if [ "${PRERELEASE:-}" = 1 ]; then
        prerelease_args+=(--prerelease --latest=false)
        title_version="${TAG#"${PROJECT}/v"}"
    fi
    if [ -n "${UNCOMMITTED_NOTES:-}" ]; then notes_ref=; fi
    changelog_dir=$(mktemp -d)
    trap 'rm -rf "$changelog_dir"' EXIT
    local bundle="$changelog_dir/$NOTES_ASSET"
    seed_notes "$bundle" "$changelog_dir/english.md" "$notes_ref"
    edit_notes_bundle "$bundle" "$changelog_dir/english.md"
    (cd "$REPO_ROOT" && node scripts/changelog.mjs render "projects/$PROJECT" "$VERSION" --ref "$sha") > "$changelog_dir/CHANGELOG.md"
    NOTES_FILE="$bundle" NOTES_REF="$notes_ref" release_body "$(cat "$changelog_dir/CHANGELOG.md")" > "$changelog_dir/notes.md"
    if gh release view -R "$REPO" "$TAG" --json isDraft >/dev/null 2>&1; then
        echo "Updating GitHub release ${TAG}..."
        gh release edit -R "$REPO" "$TAG" "${prerelease_args[@]}" --title "$(project_display_name "$PROJECT") v${title_version}" --notes-file "$changelog_dir/notes.md"
    else
        echo "Drafting GitHub release ${TAG} at ${sha}..."
        gh release create -R "$REPO" "$TAG" --draft --target "$sha" "${prerelease_args[@]}" --title "$(project_display_name "$PROJECT") v${title_version}" --notes-file "$changelog_dir/notes.md"
    fi
    if [ "$KIND" = wrt ]; then reconcile_wrt_release_packages "$expected_apks"; fi
    gh release upload -R "$REPO" "$TAG" "$changelog_dir/CHANGELOG.md" "$bundle" --clobber
)

cmd_publish_gh_release() {
    require_kind os cli deb npm wrt
    if [ "$(gh release view -R "$REPO" "$TAG" --json isDraft --jq .isDraft)" = true ]; then
        echo "Publishing GitHub release ${TAG}..."
        gh release edit -R "$REPO" "$TAG" --draft=false
    fi
}

cmd_push() {
    case "$KIND" in
        os)
            enter_release_dir
            echo "Uploading OS images to ${S3_BUCKET}/v${VERSION}/ ..."
            for platform in $OS_PLATFORMS; do
                for ext in $(os_image_exts "$platform"); do
                    for file in *_"$platform"."$(os_image_file_ext "$ext")"; do
                        [ -f "$file" ] || continue
                        echo "  $file"
                        s3cmd put -P "$file" "${S3_BUCKET}/v${VERSION}/$file"
                    done
                done
            done
            ;;
        cli)
            enter_release_dir
            local files file
            mapfile -t files < <(cli_binaries)
            echo "Uploading start-cli binaries to GitHub release ${TAG}..."
            for file in "${files[@]}"; do
                gh release upload -R "$REPO" "$TAG" "$file" --clobber
            done
            publish_debs
            ;;
        deb)
            enter_release_dir
            publish_debs
            ;;
        npm)
            echo "Building and publishing ${SDK_NPM_PACKAGE}@${VERSION} to npm..."
            make -C "$REPO_ROOT/projects/start-sdk" publish ${OTP:+OTP=$OTP}
            ;;
        wrt)
            enter_release_dir
            echo "Uploading StartWRT images to ${STARTWRT_S3_BUCKET}/v${VERSION}/ ..."
            local file
            for file in $(wrt_images); do
                echo "  $file"
                s3cmd put -P "$file" "${STARTWRT_S3_BUCKET}/v${VERSION}/$file"
            done
            ;;
    esac
}

cmd_index() {
    require_kind os wrt
    local NOTES_FILE
    NOTES_FILE=$(mktemp)
    if ! download_notes_bundle "$NOTES_FILE"; then
        rm -f "$NOTES_FILE"
        >&2 echo "  ✗ GitHub release ${TAG} has no ${NOTES_ASSET}; run create-gh-release first."
        return 1
    fi
    index_promote
    rm -f "$NOTES_FILE"
}

index_promote() {
    case "$KIND" in
        os)
            _INDEX_REGISTRY=""
            resolve_os_commit
            local NOTES_REF="$(tag_commit_sha)"
            refresh_registry_notes "$STARTOS_SOURCE_REGISTRY"
            load_registry_index "$STARTOS_TARGET_REGISTRY"
            if [ "${PRERELEASE:-}" = 1 ] \
                && jq -e --arg v "$VERSION" '.versions[$v]' <<< "$_INDEX_JSON" >/dev/null; then
                start-cli --registry="$STARTOS_TARGET_REGISTRY" registry os version remove "$VERSION"
            fi
            echo "Promoting OS ${VERSION}: ${STARTOS_SOURCE_REGISTRY} -> ${STARTOS_TARGET_REGISTRY} ..."
            start-cli registry os promote --from "$STARTOS_SOURCE_REGISTRY" --to "$STARTOS_TARGET_REGISTRY" --expected-git-hash "$NOTES_REF" "$VERSION"
            ;;
        wrt)
            # Promote the version (+ its img/squashfs assets) from the source
            # (beta) registry into production — the same index-copy +
            # developer-key re-sign as the OS; the images stay on the StartWRT
            # S3 bucket, so nothing is re-uploaded.
            local NOTES_REF="$(tag_commit_sha)"
            refresh_registry_notes "$STARTWRT_SOURCE_REGISTRY"
            echo "Promoting StartWRT ${VERSION}: ${STARTWRT_SOURCE_REGISTRY} -> ${STARTWRT_TARGET_REGISTRY} ..."
            start-cli registry os promote --from "$STARTWRT_SOURCE_REGISTRY" --to "$STARTWRT_TARGET_REGISTRY" "$VERSION"
            ;;
    esac
}

# Empty for a tree whose packages trust no feed.
wrt_feed_keyring() {
    git -C "$REPO_ROOT" show "$1:projects/start-wrt/build.mk" |
        sed -nE 's/^STARTWRT_FEED_KEYRING[[:space:]]*:=[[:space:]]*//p'
}

# The public key the release's packages install. Empty without a feed.
wrt_feed_pubkey() (
    local keyring tmp
    keyring=$(wrt_feed_keyring "$1") || return
    [ -n "$keyring" ] || return 0
    tmp=$(mktemp -d) || return
    trap 'rm -rf "$tmp"' EXIT
    if ! { git -C "$REPO_ROOT" show "$1:projects/start-wrt/build/apk-key.mjs" > "$tmp/apk-key.mjs" \
        && git -C "$REPO_ROOT" show "$1:$keyring" > "$tmp/keyring" \
        && node "$tmp/apk-key.mjs" public "$tmp/keyring"; }; then
        >&2 echo "  ✗ Cannot derive the feed key from ${keyring} at $1."
        return 1
    fi
)

wrt_feed_receipt() { printf '%s/published/%s/%s\n' "$STARTWRT_FEED_S3" "$VERSION" "$1"; }

# Completion survives replacement of the live index by another release.
wrt_feed_published() {
    local sha keyring receipt
    sha=$(release_commit_sha) || return
    keyring=$(wrt_feed_keyring "$sha") || return
    [ -n "$keyring" ] || return 0
    receipt=$(s3cmd get "$(wrt_feed_receipt "$sha")" - 2>/dev/null) || return
    [ "$receipt" = "$sha" ]
}

# A feed signed with another key than the trusted one fails every router's `apk update`.
wrt_check_feed_key() {
    local trusted signing
    if [ ! -r "$STARTWRT_APK_KEY" ]; then
        >&2 echo "  ✗ No feed signing key at ${STARTWRT_APK_KEY}; set STARTWRT_APK_KEY to the production key."
        return 1
    fi
    trusted=$(openssl pkey -pubin -outform DER <<< "$1" 2>/dev/null | sha256sum)
    signing=$(openssl pkey -in "$STARTWRT_APK_KEY" -pubout -outform DER 2>/dev/null | sha256sum)
    if [ "$signing" != "$trusted" ] || [ "$signing" = "$(sha256sum < /dev/null)" ]; then
        >&2 echo "  ✗ ${STARTWRT_APK_KEY} is not the key ${TAG}'s packages trust, its feed keyring's P-521 signing subkey."
        return 1
    fi
}

wrt_pre_check_feed() {
    local sha trusted
    sha=$(release_commit_sha) || return
    trusted=$(wrt_feed_pubkey "$sha") || return
    [ -n "$trusted" ] || return 0
    wrt_check_feed_key "$trusted" || return
    if ! command -v s3cmd >/dev/null; then
        >&2 echo "  ✗ s3cmd not installed (needed to publish the StartWRT feed)"
        return 1
    fi
    echo "  ✓ ${STARTWRT_APK_KEY} signs the feed ${TAG}'s packages trust"
}

wrt_sign_feed() { "$REPO_ROOT/projects/start-wrt/build/apk-feed.sh" "$@"; }
wrt_upload_feed() { "$SCRIPT_DIR/s3-put-apk-feed.sh" "$@"; }

cmd_feed() (
    require_kind wrt
    local sha trusted expected dir name feed
    sha=$(release_commit_sha) || return
    trusted=$(wrt_feed_pubkey "$sha") || return
    if [ -z "$trusted" ]; then
        echo "Skipping feed: ${TAG}'s packages trust no feed key."
        return 0
    fi
    wrt_check_feed_key "$trusted" || return
    expected=$(wrt_expected_packages "$sha") || return
    dir=$(release_dir)
    local -a packages=()
    while IFS= read -r name; do
        [ -n "$name" ] || continue
        if [ ! -f "$dir/$name" ]; then
            >&2 echo "  ✗ ${dir}/${name} is missing; run pull first."
            return 1
        fi
        packages+=("$dir/$name")
    done <<< "$expected"
    feed=$(mktemp -d) || return
    trap 'rm -rf "$feed"' EXIT
    echo "Publishing ${#packages[@]} packages to ${STARTWRT_FEED_S3} ..."
    wrt_sign_feed "$STARTWRT_APK_KEY" "$feed" "${packages[@]}" \
        && wrt_upload_feed "$feed" "$STARTWRT_FEED_S3" \
        && printf '%s\n' "$sha" > "$feed/published" \
        && s3cmd put "$feed/published" "$(wrt_feed_receipt "$sha")"
)

cmd_register() {
    require_kind wrt
    local payload notes
    payload=$(registry_notes) || return
    check_registry_notes_cli || return
    notes=$(jq -r '.releaseNotes' <<< "$payload")
    # Register + index a CI build into the source (beta) registry, where beta
    # routers soak it before `release` promotes it into production. Normally
    # the CI deploy job (start-wrt.yaml) does this itself right after the S3
    # upload — this is the manual fallback (same commands; keep in sync). Run
    # pull-gha first: registering needs the image files locally to compute the
    # signed blake3 commitments. The compat range is the set of installed
    # versions allowed to upgrade to this one.
    enter_release_dir
    echo "Registering StartWRT ${VERSION} in ${STARTWRT_SOURCE_REGISTRY}..."
    start-cli --registry="$STARTWRT_SOURCE_REGISTRY" registry os version add \
        "$VERSION" "$notes" "${STARTWRT_COMPAT_FLOOR} <=$VERSION"

    # start-cli infers the asset slot from the file extension and only accepts
    # iso/img/squashfs. Both images ship gzipped, so present each under a
    # hardlink whose extension names its slot: the sdcard image as .img (the
    # fresh-install slot) and the sysupgrade image as .squashfs (start-os's
    # update-asset slot). The indexed URLs still point at the honestly-named
    # .img.gz files on S3 (the registry only requires the URL's bytes to match
    # the signed blake3 commitment, which the hardlinks share).
    local file index_file
    for file in $(wrt_images); do
        case "$file" in
            *-sdcard.img.gz) index_file="${file%.img.gz}.img" ;;
            *-sysupgrade.img.gz) index_file="${file%.img.gz}.squashfs" ;;
            *) index_file="$file" ;;
        esac
        [ "$index_file" = "$file" ] || ln -f "$file" "$index_file"
        echo "Indexing $file for platform ${STARTWRT_PLATFORM}..."
        start-cli --registry="$STARTWRT_SOURCE_REGISTRY" registry os asset add \
            --platform="$STARTWRT_PLATFORM" --version="$VERSION" \
            "$index_file" "$STARTWRT_S3_CDN/v$VERSION/$file"
    done
}

# Release assets keep their signer when the key gains a subkey.
start9_signature() {
    gpg --no-options --local-user "${START9_GPG_KEY}!" --yes --detach-sign --armor -o "$2" -- "$1"
}

cmd_sign() {
    require_kind os cli deb wrt
    if [ -n "${REUSED_OS_RELEASE:-}" ]; then
        (
            dir=$(mktemp -d)
            trap 'rm -rf "$dir"' EXIT
            gh release download -R "$REPO" "$(jq -r .tagName <<< "$REUSED_OS_RELEASE")" \
                --pattern signatures.tar.gz --output "$dir/signatures.tar.gz"
            gh release upload -R "$REPO" "$TAG" "$dir/signatures.tar.gz" --clobber
        )
        return
    fi
    enter_release_dir
    resolve_gh_user

    local files file
    mapfile -t files < <(release_files)
    rm -rf signatures
    mkdir signatures
    for file in "${files[@]}"; do
        start9_signature "$file" "signatures/${file}.start9.asc"
        if [ -n "$GH_USER" ] && [ -n "$GH_GPG_KEY" ]; then
            gpg -u "$GH_GPG_KEY" --yes --detach-sign --armor -o "signatures/${file}.${GH_USER}.asc" "$file"
        fi
    done

    gpg --export -a "$START9_GPG_KEY" > signatures/start9.key.asc
    if [ -n "$GH_USER" ] && [ -n "$GH_GPG_KEY" ]; then
        gpg --export -a "$GH_GPG_KEY" > "signatures/${GH_USER}.key.asc"
    else
        >&2 echo 'Warning: could not determine GitHub user or GPG signing key, skipping personal signature'
    fi
    tar -czf signatures.tar.gz -C signatures .

    gh release upload -R "$REPO" "$TAG" signatures.tar.gz --clobber
}

cmd_cosign() {
    require_kind os cli deb wrt
    enter_release_dir
    resolve_gh_user

    if [ -z "$GH_USER" ] || [ -z "$GH_GPG_KEY" ]; then
        >&2 echo 'Error: could not determine GitHub user or GPG signing key'
        >&2 echo "Set GH_USER and/or configure an OpenPGP git user.signingkey"
        exit 1
    fi

    echo "Downloading existing signatures..."
    gh release download -R "$REPO" "$TAG" -p "signatures.tar.gz" -D "$(pwd)" --clobber
    rm -rf signatures
    mkdir signatures
    tar -xzf signatures.tar.gz -C signatures
    rm -f "signatures/"*".${GH_USER}.asc" "signatures/${GH_USER}.key.asc"

    echo "Adding personal signatures as $GH_USER..."
    local files file
    mapfile -t files < <(release_files)
    for file in "${files[@]}"; do
        gpg -u "$GH_GPG_KEY" --yes --detach-sign --armor -o "signatures/${file}.${GH_USER}.asc" "$file"
    done
    gpg --export -a "$GH_GPG_KEY" > "signatures/${GH_USER}.key.asc"

    tar -czf signatures.tar.gz -C signatures .
    gh release upload -R "$REPO" "$TAG" signatures.tar.gz --clobber
    echo "Done. Personal signatures for $GH_USER added to ${TAG}."
}

# Sign each indexed asset with your developer key on the production registry.
cmd_cosign_registry() {
    require_kind os wrt
    enter_release_dir
    local registry slot platform url published file tmp
    case "$KIND" in
        os) registry=$STARTOS_TARGET_REGISTRY ;;
        wrt) registry=$STARTWRT_TARGET_REGISTRY ;;
    esac
    load_registry_index "$registry"
    if ! jq -e --arg v "$VERSION" '.versions[$v]' <<< "$_INDEX_JSON" >/dev/null 2>&1; then
        >&2 echo "  ✗ ${registry} has no ${VERSION} entry or its index could not be loaded"
        return 1
    fi
    while read -r slot platform; do
        url=$(asset_url "$registry" "$slot" "$platform")
        if [ -z "$url" ]; then
            >&2 echo "  (no '$slot' asset indexed for $platform on $registry, skipping)"
            continue
        fi
        published=$(basename "$url")
        if ! matches_commitment "$published" "$registry" "$slot" "$platform"; then
            >&2 echo "  ✗ ${published} is missing or does not match the commitment on ${registry} — run 'pull' first"
            return 1
        fi
        # start-cli infers the slot from the file extension.
        file=$published tmp=""
        if [ "${published##*.}" != "$slot" ]; then
            tmp=$(mktemp -d "$(pwd)/.cosign-${platform}-${slot}.XXXXXX")
            file="${tmp}/${published}.${slot}"
            ln -s "$(pwd)/${published}" "$file"
        fi
        echo "  ${slot} ${platform} -> ${published}"
        start-cli --registry="$registry" registry os asset sign --version "$VERSION" --platform "$platform" "$file"
        [ -z "$tmp" ] || rm -rf "$tmp"
    done < <(registry_slots)
    echo "Done. Developer signatures added to ${VERSION} on ${registry}."
}

release_body() {
    echo "<!-- Generated by scripts/manage-release.sh from the ${NOTES_ASSET} asset and optional projects/${PROJECT}/release-notes/${VERSION}.pre-update.md — edits made here are overwritten; re-run create-gh-release to edit the notes. -->"
    echo
    composed_notes
    echo
    local changes
    changes=$(printf '%s' "$1" | (cd "$REPO_ROOT" && node scripts/changelog.mjs section "$VERSION"))
    echo '<details>'
    echo "$CHANGELOG_SUMMARY"
    echo
    echo "${changes:-No changelog entries.}"
    echo
    echo '</details>'
    echo
    generated_sections
}

generated_sections() {
    if [ -n "${REUSED_OS_RELEASE:-}" ]; then
        jq -j .body <<< "$REUSED_OS_RELEASE" | awk -v heading="$IMAGE_DOWNLOADS_HEADING" '
            $0 == heading {section=""; assets=1}
            assets {section=section $0 ORS}
            END {printf "%s", section}
        '
        return
    fi
    local platform
    case "$KIND" in
        os)
            echo "$IMAGE_DOWNLOADS_HEADING"
            echo
            echo "| Hardware | Image | Download |"
            echo "| --- | --- | --- |"
            local ext url row hardware image described
            load_registry_index "$STARTOS_SOURCE_REGISTRY"
            described=""
            for row in "${OS_DOWNLOAD_ROWS[@]}"; do
                IFS='|' read -r hardware image platform <<< "$row"
                described="${described}${platform} "
                for ext in $(os_image_exts "$platform"); do
                    # squashfs is the over-the-air update asset, not a download.
                    [ "$ext" != squashfs ] || continue
                    url=$(asset_url "$STARTOS_SOURCE_REGISTRY" "$ext" "$platform")
                    [ -n "$url" ] || continue
                    if [ "$ext" = img ]; then
                        url="${url} \"gzip-compressed — Raspberry Pi Imager and balenaEtcher flash it without unpacking\""
                    fi
                    echo "| ${hardware} | ${image} | [${ext^^}](${url}) |"
                done
            done
            for platform in $OS_PLATFORMS; do
                case "$described" in
                    *"${platform} "*) ;;
                    *) >&2 echo "No OS_DOWNLOAD_ROWS entry for ${platform} — it would be missing from the release notes" ; return 1 ;;
                esac
            done
            echo
            local imgs
            mapfile -t imgs < <(release_files)
            checksum_block "OS Images" "${imgs[@]}"
            ;;
        cli)
            local bins debs
            mapfile -t bins < <(cli_binaries)
            checksum_block "start-cli" "${bins[@]}"
            mapfile -t debs < <(deb_files)
            checksum_block "start-cli packages" "${debs[@]}"
            ;;
        deb)
            local debs
            mapfile -t debs < <(deb_files)
            checksum_block "${PROJECT} packages" "${debs[@]}"
            ;;
        wrt)
            echo "$IMAGE_DOWNLOADS_HEADING"
            echo
            echo "| Hardware | Image | Download |"
            echo "| --- | --- | --- |"
            local row hardware image slot tip url imgs apks
            load_registry_index "$STARTWRT_SOURCE_REGISTRY"
            for row in "${WRT_DOWNLOAD_ROWS[@]}"; do
                IFS='|' read -r hardware image slot tip <<< "$row"
                url=$(asset_url "$STARTWRT_SOURCE_REGISTRY" "$slot" "$STARTWRT_PLATFORM")
                [ -n "$url" ] || continue
                echo "| ${hardware} | ${image} | [IMG](${url}${tip:+ \"${tip}\"}) |"
            done
            echo
            mapfile -t apks < <(wrt_packages)
            if [ "${#apks[@]}" -gt 0 ]; then
                echo "$WRT_PACKAGES_HEADING"
                echo
                echo "For a 64-bit ARM or x86 router already running OpenWrt 25.12 or newer, the \`startwrt-*.apk\` packages are attached to this release, one per OpenWrt package architecture. The [install guide](${WRT_PACKAGES_GUIDE}) says which one a router takes."
                echo
            fi
            mapfile -t imgs < <(wrt_images)
            checksum_block "StartWRT" "${imgs[@]}"
            checksum_block "StartWRT packages" "${apks[@]}"
            ;;
    esac
}

checksum_block() {
    local title=$1
    shift
    [ "$#" -gt 0 ] || return 0
    echo "## ${title} Checksums"
    echo
    echo "### SHA-256"
    echo '```'
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$@"
    else
        # macOS ships shasum but not coreutils' sha256sum; same output format.
        shasum -a 256 "$@"
    fi
    echo '```'
    echo
    echo "### BLAKE-3"
    echo '```'
    b3sum "$@"
    echo '```'
}

cmd_notes() {
    require_kind os cli deb npm wrt
    curated_notes
}

cmd_registry_notes() {
    require_kind os cli deb npm wrt
    registry_notes
}

cmd_body() {
    require_kind os cli deb npm wrt
    if [ "$KIND" != npm ]; then
        enter_release_dir
    fi
    local changelog
    changelog=$(cd "$REPO_ROOT" && node scripts/changelog.mjs render "projects/$PROJECT" "$VERSION")
    release_body "$changelog"
}

select_prerelease_tag() {
    local name number highest=0
    while read -r name; do
        number="${name#"${PROJECT}/v${VERSION}-rc."}"
        if [ "$number" -gt "$highest" ]; then highest=$number; fi
    done < <(prerelease_tags)
    TAG="${PROJECT}/v${VERSION}-rc.$((highest + 1))"
}

cmd_pre_release() {
    require_kind os
    local PRERELEASE=1
    local STARTOS_TARGET_REGISTRY="$STARTOS_SOURCE_REGISTRY"
    local STARTOS_SOURCE_REGISTRY="$STARTOS_ALPHA_REGISTRY"
    local TAG
    resolve_os_commit
    assert_metadata_matches_adopted
    select_prerelease_tag
    cmd_release
}

cmd_release() {
    local REUSED_OS_RELEASE="" step draft_sha
    if [ "$KIND" = os ]; then
        resolve_os_commit
        if [ -z "${FORCE:-}" ]; then REUSED_OS_RELEASE=$(reusable_os_release); fi
    fi
    for step in $(release_steps); do
        if [ -n "$REUSED_OS_RELEASE" ]; then
            case "$step" in
                pull)
                    echo "Skipping ${step}: reusing assets from $(jq -r .tagName <<< "$REUSED_OS_RELEASE")."
                    continue
                    ;;
            esac
        fi
        if [ -n "${DONE[$step]:-}" ] && [ -z "${FORCE:-}" ]; then
            # Untagged drafts pin the build when reusing release metadata.
            if [ "$step" = create-gh-release ] && [ -z "${DONE[tag]:-}" ]; then
                draft_sha=$(gh release view -R "$REPO" "$TAG" --json targetCommitish --jq .targetCommitish)
                if [ "$draft_sha" != "$(tag_commit_sha)" ]; then
                    >&2 echo "  ✗ Draft ${TAG} targets ${draft_sha}, but the selected artifacts were built from $(tag_commit_sha)."
                    >&2 echo "Recreate the draft for the selected build or release its original build."
                    return 1
                fi
            fi
            echo "Skipping ${step}: already published."
            continue
        fi
        # Once the debs are out, the files left to sign are the published ones.
        if [ "$step" = pull-alpha ] && [ -n "${DONE[push]:-}" ] && [ -z "${FORCE:-}" ]; then
            step=pull
        fi
        "cmd_${step//-/_}"
    done
}

usage() {
    cat << 'EOF'
Usage: manage-release.sh <subcommand> <project>

Projects:
  start-os        OS images (iso/squashfs, raspberrypi img.gz) -> S3 + registry
                  OS index
  start-cli       per-triple binaries -> GitHub release; per-arch .deb -> apt + GitHub
  start-tunnel    per-arch .deb -> apt repo + GitHub release
  start-registry  per-arch .deb -> apt repo + GitHub release
  start-sdk       npm package -> npm + GitHub release
  start-wrt       flashable images (sdcard + sysupgrade .img.gz) -> S3 +
                  StartWRT registries (CI's deploy indexes into beta; `release`
                  promotes beta -> production); OpenWrt packages (.apk) from
                  the deploy run (RUN_ID) -> GitHub release + the stable apk
                  feed (`feed`)

Version is read from the project's manifest (Cargo.toml — for start-wrt the ctrl
crate's — or package.json for start-sdk); the git tag / GitHub release is
<project>/v<version>.

Subcommands:
  pre-release        start-os only: promote alpha -> beta and publish a GitHub
                     prerelease tagged start-os/v<VERSION>-rc.N. N increments
                     on every invocation; the beta listing is replaced.
                     The image's internal version stays unchanged. Same-commit
                     prereleases reuse their published image metadata and
                     signatures, as described under release.
  pre-check          Verify changelog fragments and their version severity,
                     and report which release steps are already published
                     (tag, GitHub release, uploads, registry, signatures).
                     Fails on a fully released version.
  alpha-commit       Print the commit alpha's current build of this project came
                     from. `git checkout "$(... alpha-commit <project>)"` puts a
                     tree on it. (cli/deb.)
  pull-alpha         Stage a deb release by promoting the `alpha` apt suite's
                     current build — what CI published and testers have been
                     running. The whole chain is verified against the suite
                     signature (apt/start9-alpha.gpg).
                     The tag follows the artifact: with COMMIT unset this adopts
                     the commit alpha built and tags there, which is usually not
                     HEAD, since each product's workflow is path-filtered. It
                     says which commit, and prints the matching `git checkout`.
                     Set COMMIT to assert a different one and it fails instead of
                     overriding you. This is what `release` uses. For start-cli
                     it also pulls the per-triple binaries from a run, which have
                     no channel to promote from. (cli/deb.)
  pull-gha           Download build artifacts from a GitHub Actions run.
                     Fails unless the run built the commit being tagged
                     (COMMIT, default HEAD). StartWRT image-only runs stage
                     images without packages; release still requires every APK.
                     (os/cli/deb/wrt; set RUN_ID or you'll be prompted.)
  pull               Download the released assets from their official location
                     (registry / apt repo / GitHub release / npm).
  create-gh-release  Pick the release's highlights (release-notes: true are
                     checked; tab rewords one; security fragments are always
                     included), edit the compiled notes in $VISUAL/$EDITOR
                     (default: sensible-editor), translate them into every
                     locale with the claude CLI, then draft (or
                     update) the GitHub release at the commit being tagged with
                     the notes, an expandable changelog, the full-history
                     attachment, and the prettier-formatted notes for every
                     locale as release-notes.json. A release or prerelease after
                     a prerelease of its version starts from that prerelease's
                     notes and offers only the fragments added since. Re-running
                     starts from the uploaded notes. Runs before `tag`: tag CI
                     archives release-notes.json onto master, and `index`
                     publishes it to the registry. (all projects.)
  tag                Create and push the <project>/v<version> git tag. Fails if
                     pull-gha'd assets were built from a different commit.
  publish-gh-release Publish the drafted GitHub release once the tag exists.
                     (all projects.)
  push               Upload artifacts to their destination (S3 for os, GitHub
                     release + apt for cli/deb, npm publish for sdk). For os this
                     normally runs in CI; use it for a manual re-publish.
  index              Set the release's edited notes on the source registry and
                     promote the version into the production registry. (os:
                     pre-release promotes alpha into beta. wrt: CI indexes into
                     beta.)
  feed               wrt only: sign the release's OpenWrt packages with the
                     production key (STARTWRT_APK_KEY) into the stable apk
                     feed that packages install and update from, and upload
                     it. Needs s3cmd for the StartWRT bucket. A release whose
                     packages trust no feed key skips it.
  register           wrt only: register + index a CI build's images into the
                     source (beta) registry, pointing at their S3/CDN URLs.
                     Manual fallback — the CI deploy normally does this. Run
                     pull-gha first; beta routers then soak the version
                     until `release` promotes it.
  sign               Sign artifacts with the Start9 org key (+ personal key if
                     available) and upload signatures.tar.gz. (os/cli/deb/wrt.)
  cosign             Add your personal GPG signature to an existing release's
                     signatures.tar.gz. (os/cli/deb/wrt; run 'pull' first.)
  cosign-registry    Add your start-cli developer-key signature to each asset
                     indexed on the target (production) registry.
                     (os/wrt; run 'pull' first.)
  notes              Print compiled Highlights and release-manager framing,
                     prefixed by optional release-notes/<version>.pre-update.md
                     and a full-changelog link. English Markdown. (all projects.)
  check-registry-notes-cli
                     Check the installed CLI supports translated registry notes.
  registry-notes     Print registry publishing JSON with releaseNotes as a string
                     or locale map, including localized warnings and changelog
                     links. (all projects.)
  body               Print the whole GitHub release body: notes, an expandable
                     changelog, downloads and checksums. (all projects.)
  release            Run the full applicable pipeline for the project, skipping
                     the steps pre-check finds already published — re-running
                     after a failure resumes at the step that failed. StartOS
                     reuses a published same-commit prerelease's image links,
                     checksums and signatures, without downloading or signing
                     the images again. Notes still receive a final edit.

Environment variables:
  VERSION                  Override the version (default: read from the manifest)
  CHANGELOG_REF            Link to change fragments at this ref (CI passes the
                           built commit). Unset links to the GitHub release.
  RUN_ID                   GitHub Actions run id/url for pull-gha, and for
                           start-wrt's pull (the deploy run of its images)
  STARTWRT_APK_KEY         start-wrt's production feed signing key (default:
                           ~/.startos/startwrt-apk.key.pem)
  COMMIT                   Commit to tag (default: HEAD)
  FORCE                    Set to 1 to re-release an already-released version:
                           run every step even if published, force-move the tag,
                           and downgrade pre-check's "already released" failure to
                           a warning (idempotent steps only; npm republish always
                           fails)
  UNCOMMITTED_NOTES        Set to 1 to release curated notes that differ from the
                           tagged commit; commit them to master afterwards
  VISUAL, EDITOR           Editor create-gh-release opens the notes in (default:
                           sensible-editor when installed, otherwise vi)
  NO_TRANSLATE             Set to 1 to publish English notes without translating
                           them with the claude CLI
  CLEAN                    Set to 1 to wipe and recreate the release directory
  GH_USER                  Override GitHub username (default: autodetected via gh)
  OTP                      npm one-time password for start-sdk publish
                           (prompted for at publish time if unset)

Registries are scoped per project (the OS and StartWRT promote source -> target):
  STARTOS_ALPHA_REGISTRY    registry pre-release pulls/promotes from (default: alpha)
  STARTOS_SOURCE_REGISTRY   registry release promotes from, and pre-release
                            promotes into (default: beta)
  STARTOS_TARGET_REGISTRY   registry the OS release promotes into (default: production)
  STARTWRT_SOURCE_REGISTRY  registry CI (or `register`) indexes into and the
                            StartWRT release pulls/promotes from (default: beta)
  STARTWRT_TARGET_REGISTRY  registry the StartWRT release promotes into
                            (default: production)
  STARTWRT_COMPAT_FLOOR     oldest version allowed to upgrade to this StartWRT
                            release (default: >=0.1.0-beta.1)
EOF
}

SUBCOMMAND="${1:-}"
PROJECT="${2:-}"

if [ -z "$SUBCOMMAND" ] || [ "$SUBCOMMAND" = "-h" ] || [ "$SUBCOMMAND" = "--help" ]; then
    usage
    exit 0
fi

if ! KIND=$(project_kind "$PROJECT"); then
    >&2 echo "Unknown or missing project: '${PROJECT}'"
    >&2 echo "Projects: $(node "$SCRIPT_DIR/changelog.mjs" projects)"
    exit 2
fi

# Without the `!`, errexit takes a failing derivation at the assignment itself
# and the script exits mute — the state this message exists to describe.
if ! VERSION="${VERSION:-$(derive_version "$PROJECT")}" || [ -z "$VERSION" ]; then
    >&2 echo "Could not derive ${PROJECT}'s version from its manifest; pass VERSION=<version> to override."
    exit 1
fi
TAG="${PROJECT}/v${VERSION}"

case "$SUBCOMMAND" in
    pre-release) cmd_pre_release ;;
    pre-check) cmd_pre_check ;;
    pull-gha) cmd_pull_gha ;;
    pull-alpha) cmd_pull_alpha ;;
    alpha-commit) cmd_alpha_commit ;;
    pull) cmd_pull ;;
    tag) cmd_tag ;;
    create-gh-release) cmd_create_gh_release ;;
    publish-gh-release) cmd_publish_gh_release ;;
    push) cmd_push ;;
    index) cmd_index ;;
    feed) cmd_feed ;;
    register) cmd_register ;;
    sign) cmd_sign ;;
    cosign) cmd_cosign ;;
    cosign-registry) cmd_cosign_registry ;;
    notes) cmd_notes ;;
    registry-notes) cmd_registry_notes ;;
    check-registry-notes-cli) check_registry_notes_cli ;;
    body) cmd_body ;;
    release) cmd_release ;;
    *)
        >&2 echo "Unknown subcommand: '${SUBCOMMAND}'"
        usage
        exit 2
        ;;
esac
