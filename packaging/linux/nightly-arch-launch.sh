#!/bin/sh
# The FilmCraft Nightly launcher for the Arch handoff (packaging/linux/nightly-arch-tar.sh): the
# real GUI stays in .filmcraft-nightly/, and this starts it with the Launcher's private profile,
# as every other Nightly package does.
set -eu

bin="$(dirname "$0")/.filmcraft-nightly/filmcraft"

# The Launcher's protocol, a bare version query and the usage screen pass through untouched: the
# first already names its profile, the others must answer without one.
case "${1-}" in
  --launch-profile | --profile-root | --version | -V | --help | -h) exec "$bin" "$@" ;;
esac
# A caller-written `--` already separates the files from the options: drop it, so the launcher's
# own separator never arrives as a file name.
if [ "${1-}" = -- ]; then shift; fi
# A Nightly refuses a profile path with a link in it, and some systems link a folder above the home
# folder (Fedora Atomic: /home -> var/home). So name the data folder by its real path. A link below
# it is left as named, and the app still refuses that one.
data="${XDG_DATA_HOME:-${HOME:-}/.local/share}"
case "$data" in
  /*) if [ -n "${XDG_DATA_HOME:-}${HOME:-}" ] && mkdir -p -- "$data" 2>/dev/null && real="$(CDPATH='' cd -P -- "$data" 2>/dev/null && pwd -P)"; then data="$real"; fi ;;
esac
profile="$data/filmcraft-nightly/profile"
exec "$bin" --launch-profile nightly-v1 --profile-root "$profile" -- "$@"
