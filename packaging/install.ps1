<#
Installs git-zippy for the current user. No administrator rights needed.

  install.cmd                  %LOCALAPPDATA%\Programs\zippy-git
  install.cmd -Dir DIR         another folder
  install.cmd -NoConfigure     only copy the program and set PATH, leave git's settings

Running it again with a newer download upgrades in place.
#>
param(
    [string]$Dir = (Join-Path $env:LOCALAPPDATA 'Programs\zippy-git'),
    [switch]$NoConfigure,
    # For the tests: a registry key to use in place of the user's real PATH.
    [string]$EnvironmentKey = 'Environment'
)
$ErrorActionPreference = 'Stop'

function Fail($message) {
    [Console]::Error.WriteLine("install: $message")
    exit 1
}

function Same-Folder($a, $b) {
    [Environment]::ExpandEnvironmentVariables($a).Trim('"').TrimEnd('\') -ieq $b.TrimEnd('\')
}

try {
    $source = Join-Path $PSScriptRoot 'git-zippy.exe'
    if (-not (Test-Path -LiteralPath $source)) {
        Fail 'git-zippy.exe is not next to this script; unpack the whole download first (right-click, Extract All)'
    }
    $version = & $source version
    if ($LASTEXITCODE -ne 0) { Fail 'git-zippy.exe does not run on this computer (it needs 64-bit Windows 10 or newer)' }

    $Dir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Dir)
    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    $target = Join-Path $Dir 'git-zippy.exe'

    # Copy first, then rename. Windows refuses to overwrite a program that is
    # running but allows renaming it, so an upgrade works while git is busy.
    Get-ChildItem -LiteralPath $Dir -Filter 'git-zippy.exe.old-*' |
        Remove-Item -Force -ErrorAction SilentlyContinue
    $new = "$target.new"
    Copy-Item -LiteralPath $source -Destination $new -Force
    Unblock-File -LiteralPath $new
    $old = $null
    if (Test-Path -LiteralPath $target) {
        $old = "$target.old-$PID"
        Move-Item -LiteralPath $target -Destination $old -Force
    }
    try { Move-Item -LiteralPath $new -Destination $target }
    catch {
        if ($old) { Move-Item -LiteralPath $old -Destination $target }
        throw
    }
    if ($old) { Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue }
    Write-Host "Installed ${version}: $target"

    # PATH is read and written unexpanded: entries such as %USERPROFILE%\bin
    # have to stay as they are.
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($EnvironmentKey)
    $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $entries = @($path -split ';' | Where-Object { $_ })
    if (-not ($entries | Where-Object { Same-Folder $_ $Dir })) {
        $kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { 'ExpandString' }
        $key.SetValue('Path', ((@($entries) + $Dir) -join ';'), $kind)
        # Setting any variable through .NET tells open programs that PATH changed.
        [Environment]::SetEnvironmentVariable('ZIPPY_GIT_PATH_CHANGED', $null, 'User')
        Write-Host "Added $Dir to your PATH. Terminals that are already open do not see it: open a new one."
    }
    $key.Close()

    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        Write-Host 'git was not found. Install Git for Windows, then run: git zippy install'
    }
    elseif (-not $NoConfigure) {
        # Outside any repository: only the user's settings change.
        Push-Location ([IO.Path]::GetPathRoot($env:SystemRoot))
        try { & $target install } finally { Pop-Location }
        if ($LASTEXITCODE -ne 0) { Fail "the program is installed, but 'git zippy install' failed" }
    }

    $first = Get-Command git-zippy.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($first -and $first.Source -ine $target) {
        Write-Host ''
        Write-Host "Warning: 'git zippy' runs another copy, $($first.Source), because its folder"
        Write-Host "comes first on your PATH. Remove that copy, or put $Dir first."
    }
}
catch { Fail $_.Exception.Message }
