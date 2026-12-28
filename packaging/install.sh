#!/bin/sh
# Installs git-zippy for the current user, or for everyone when run as root.
#
#   ./install.sh                  ~/.local/bin (as root: /usr/local/bin)
#   ./install.sh --dir DIR        another folder
#   ./install.sh --no-configure   only copy the program, leave git's settings
#
# Running it again with a newer download upgrades in place.
set -eu

fail() { echo "install.sh: $1" >&2; exit 1; }

here=$(cd "$(dirname "$0")" && pwd)
is_root=false
[ "$(id -u)" -ne 0 ] || is_root=true
if $is_root; then dir=/usr/local/bin; else dir=${HOME:?HOME is not set}/.local/bin; fi
configure=true

while [ $# -gt 0 ]; do
    case $1 in
        --dir) [ $# -ge 2 ] && [ -n "$2" ] || fail "--dir needs a folder"; dir=$2; shift 2 ;;
        --no-configure) configure=false; shift ;;
        -h|--help) sed -n '2,8s/^# \{0,1\}//p' "$0"; exit 0 ;;
        *) fail "unknown option $1 (see --help)" ;;
    esac
done

[ -f "$here/git-zippy" ] || fail "git-zippy is not next to this script; unpack the whole download first"
version=$("$here/git-zippy" version) || fail "this git-zippy does not run on this computer (it needs Linux x86-64 with glibc 2.28 or newer)"

mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
target=$dir/git-zippy
# Copy next to the old one and rename: a git that is running keeps its copy,
# and an interrupted install leaves the old program working. A symlink (to a
# build folder, say) is replaced, not written through.
new=$dir/.git-zippy.new.$$
trap 'rm -f "$new"' EXIT
trap 'exit 1' HUP INT TERM
cp "$here/git-zippy" "$new"
chmod 755 "$new"
mv -f "$new" "$target"
echo "Installed $version: $target"

if ! command -v git >/dev/null 2>&1; then
    echo "git was not found. Install git, then run: git zippy install"
    configure=false
fi

# As root this would write root's own ~/.gitconfig, which helps nobody else.
if $configure && $is_root; then
    echo "Now each user runs once: git zippy install"
elif $configure; then
    # Outside any repository: only the user's settings change.
    (cd / && "$target" install) || fail "the program is installed, but 'git zippy install' failed"
fi

found=$(command -v git-zippy || true)
if [ -z "$found" ]; then
    echo
    echo "$dir is not on your PATH, so 'git zippy' will not be found yet."
    echo "Add this line to ~/.profile (or your shell's own file) and log in again:"
    echo "  export PATH=\"$dir:\$PATH\""
elif [ "$found" != "$target" ] && ! [ "$found" -ef "$target" ]; then
    echo
    echo "Warning: 'git zippy' runs another copy, $found, because its folder"
    echo "comes first on your PATH. Remove that copy, or put $dir first."
fi
