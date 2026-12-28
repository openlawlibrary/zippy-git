zippy-git for Windows (64-bit)

Install:

    1. Unpack the whole download (right-click the .zip, Extract All).
    2. Double-click install.cmd. No administrator rights are needed.
    3. Open a new terminal.

This copies git-zippy.exe to %LOCALAPPDATA%\Programs\zippy-git, adds that
folder to your PATH and sets up git for your user. The program is not signed
yet, so Windows may warn about an unknown publisher.

Check, in the new terminal:

    git zippy env

Upgrade: unpack a newer download and run its install.cmd.

Uninstall: run "git zippy uninstall --local" in each repository that uses
zippy, then "git zippy uninstall", then delete the folder
%LOCALAPPDATA%\Programs\zippy-git and remove it from your PATH.

You need Git for Windows; it includes git-lfs. If you use WSL as well, install
the Linux download there: the two do not share a git.
Documentation: https://github.com/openlawlibrary/zippy-git/tree/main/docs
