#!/usr/bin/env bash
set -uo pipefail

# niello-boot-upgrade — decide at boot whether a genuinely newer
# Niello image exists, and stage it.
#
# "Newer" is judged from image metadata, never from the manifest
# digest: CI rebuilds of identical source produce a fresh digest
# every run, and the old digest-based check once pulled 4.7 GB at
# boot for a bit-identical image (and was killed mid-deploy by its
# own start timeout). An update counts when
#   - the candidate's version (org.opencontainers.image.version)
#     is strictly newer than the booted deployment's, or
#   - both images carry a source revision
#     (org.opencontainers.image.revision, stamped by CI from the
#     git SHA; the booted side reads /usr/lib/niello-revision)
#     and the revisions differ.
#
# The check runs in parallel with the greeter — nothing waits for
# it. When it stages an update it reboots to apply it only if no
# user session exists yet; with a session up, the staged
# deployment simply waits for the next reboot.

MAX_WAIT=30
INTERVAL=2
MAX_RETRIES=3
RETRY_DELAY=10
REVISION_FILE="/usr/lib/niello-revision"

log() { echo "niello-boot-upgrade: $*"; }

have_connectivity() {
    nm-online -q --timeout=1 2>/dev/null
}

elapsed=0
connected=false

while [ "$elapsed" -lt "$MAX_WAIT" ]; do
    if have_connectivity; then
        connected=true
        break
    fi
    sleep "$INTERVAL"
    elapsed=$((elapsed + INTERVAL))
done

if [ "$connected" = false ]; then
    log "no connectivity after ${MAX_WAIT}s, skipping upgrade check"
    exit 0
fi

log "connectivity confirmed, checking for update"

# --- Booted image identity --------------------------------------
# rpm-ostree status marks the booted deployment with ●; its image
# ref and Version are the ground truth for what is running. The
# first Digest in the output belongs to the default (next-boot)
# deployment.
status_out="$(rpm-ostree status 2>/dev/null)"
booted_ref="$(printf '%s\n' "$status_out" | awk '/^●/{print $2; exit}')"
booted_version="$(printf '%s\n' "$status_out" | awk '/^●/{f=1} f && /Version:/{print $2; exit}')"
default_digest_before="$(printf '%s\n' "$status_out" | grep -m1 'Digest:' | awk '{print $2}')"
local_revision="$(tr -d '[:space:]' < "$REVISION_FILE" 2>/dev/null)"
[ -n "$local_revision" ] || local_revision="unknown"

if [ -z "$booted_ref" ]; then
    log "cannot determine the booted image ref; skipping"
    exit 0
fi
registry_ref="$booted_ref"
registry_ref="${registry_ref#ostree-unverified-registry:}"
registry_ref="${registry_ref#ostree-image-signed:}"
case "$registry_ref" in
    ostree-*) log "unhandled image transport in ref '$booted_ref'; skipping"; exit 0 ;;
esac
if [ -z "$booted_version" ]; then
    log "cannot determine the booted image version; skipping"
    exit 0
fi

# --- Candidate image metadata ------------------------------------
inspect=""
attempt=1
while [ "$attempt" -le "$MAX_RETRIES" ]; do
    if inspect="$(skopeo inspect "docker://$registry_ref" 2>/dev/null)"; then
        break
    fi
    inspect=""
    log "registry inspect failed (attempt $attempt/$MAX_RETRIES)"
    attempt=$((attempt + 1))
    [ "$attempt" -le "$MAX_RETRIES" ] && sleep "$RETRY_DELAY"
done
if [ -z "$inspect" ]; then
    log "cannot inspect candidate image; skipping"
    exit 0
fi

label() {
    # $1 = label key; prints its value from the inspect JSON.
    printf '%s' "$inspect" \
        | grep -o "\"$1\": *\"[^\"]*\"" \
        | head -1 \
        | sed 's/^[^:]*: *"//; s/"$//'
}
cand_version="$(label 'org.opencontainers.image.version')"
cand_revision="$(label 'org.opencontainers.image.revision')"

# --- Decision ------------------------------------------------------
version_newer=false
if [ -n "$cand_version" ] && [ "$cand_version" != "$booted_version" ]; then
    if [ "$(printf '%s\n%s\n' "$booted_version" "$cand_version" | sort -V | tail -1)" = "$cand_version" ]; then
        version_newer=true
    fi
fi
revision_differs=false
if [ -n "$cand_revision" ] && [ "$local_revision" != "unknown" ] && [ "$cand_revision" != "$local_revision" ]; then
    revision_differs=true
fi

log "booted: version=$booted_version revision=$local_revision; candidate: version=${cand_version:-?} revision=${cand_revision:-none}"
if [ "$version_newer" = false ] && [ "$revision_differs" = false ]; then
    log "no update (same version and source revision)"
    exit 0
fi

# --- Stage, then reboot only while nobody is logged in -------------
log "update found (version_newer=$version_newer revision_differs=$revision_differs), staging"
if ! bootc upgrade; then
    log "bootc upgrade failed; not rebooting"
    exit 1
fi

status_after="$(rpm-ostree status 2>/dev/null)"
default_digest_after="$(printf '%s\n' "$status_after" | grep -m1 'Digest:' | awk '{print $2}')"
if [ "$default_digest_after" = "$default_digest_before" ]; then
    log "nothing new staged"
    exit 0
fi

user_session=false
for s in $(loginctl list-sessions --no-legend 2>/dev/null | awk '{print $1}'); do
    if [ "$(loginctl show-session "$s" -p Class --value 2>/dev/null)" = "user" ]; then
        user_session=true
        break
    fi
done
if [ "$user_session" = true ]; then
    log "update staged; a user session is active, leaving the reboot to the user"
    exit 0
fi

log "update staged; rebooting to apply"
systemctl reboot
