zippy-git for Linux (x86-64, glibc 2.28 or newer)

Install:

    ./install.sh

This copies git-zippy to ~/.local/bin and sets up git for your user. With sudo
it goes to /usr/local/bin for everyone, and each user then runs
"git zippy install" once. "./install.sh --help" lists the options.

Check:

    git zippy env

Upgrade: unpack a newer download and run its install.sh.

Uninstall: run "git zippy uninstall --local" in each repository that uses
zippy, then "git zippy uninstall", then delete ~/.local/bin/git-zippy.

You need git, and git-lfs if your repositories keep images in Git LFS.
Documentation: https://github.com/openlawlibrary/zippy-git/tree/main/docs
