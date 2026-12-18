#Requires -Version 5.1
[CmdletBinding()]
param(
    [Alias('Home')]
    [ValidateNotNullOrEmpty()]
    [string] $DevHomePath = (Join-Path $env:USERPROFILE 'wifedive-dev-home'),
    [Alias('Profile')]
    [ValidateSet('debug', 'release')]
    [string] $BuildProfile = 'debug',
    [switch] $Msi,
    [switch] $NoLaunch,
    [switch] $Reset
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
# Use the same Windows argument quoting in 5.1 and 7 for the JSON passed to portos.
$PSNativeCommandArgumentPassing = 'Legacy'

function Resolve-FullPath([string] $Path) {
    $resolved = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    return [IO.Path]::GetFullPath($resolved)
}

function Invoke-Portos {
    param(
        [string[]] $Command,
        [int[]] $Allowed = @(0)
    )

    # TOML errors can quote file contents. Windows PowerShell also treats
    # redirected native stderr as an error when ErrorActionPreference is Stop.
    $ErrorActionPreference = 'Continue'
    & $portos --home $devHome @Command *> $null
    $code = $LASTEXITCODE
    if ($code -notin $Allowed) {
        throw "portos $($Command[0]) exited $code for $devHome."
    }
    return $code
}

function Get-CanonicalDirectory([string] $Path) {
    if (-not ('WifediveDev.WindowsPath' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace WifediveDev {
    public static class WindowsPath {
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern SafeFileHandle CreateFile(string path, uint access, uint share,
            IntPtr security, uint disposition, uint flags, IntPtr template);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern uint GetFinalPathNameByHandle(SafeFileHandle handle, StringBuilder path,
            uint capacity, uint flags);

        public static string Resolve(string directory) {
            // Open an existing directory without requesting read or write access.
            using (var handle = CreateFile(directory, 0, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero)) {
                if (handle.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
                var path = new StringBuilder(32768);
                uint length = GetFinalPathNameByHandle(handle, path, (uint)path.Capacity, 0);
                if (length == 0) throw new Win32Exception(Marshal.GetLastWin32Error());
                if (length >= path.Capacity) throw new System.IO.PathTooLongException(directory);
                string final = path.ToString();
                return final.StartsWith(@"\\?\UNC\", StringComparison.OrdinalIgnoreCase)
                    ? @"\\" + final.Substring(8) : final.Substring(4);
            }
        }
    }
}
'@
    }
    $relative = [Collections.Generic.Stack[string]]::new()
    $root = [IO.Path]::GetPathRoot($Path)
    $existing = $Path.TrimEnd('\')
    while ($existing -ne $root.TrimEnd('\') -and -not (Test-Path -LiteralPath $existing -PathType Container)) {
        $relative.Push([IO.Path]::GetFileName($existing))
        $existing = [IO.Path]::GetDirectoryName($existing).TrimEnd('\')
    }
    if ($existing -eq $root.TrimEnd('\')) { $existing = $root }
    $canonical = [WifediveDev.WindowsPath]::Resolve($existing)
    foreach ($part in $relative) {
        $canonical = [IO.Path]::Combine($canonical, $part.TrimEnd(' ', '.'))
    }
    return $canonical.TrimEnd('\')
}

function Assert-SeparateHome([string] $Path, [string[]] $ProtectedHomes) {
    $comparison = [StringComparison]::OrdinalIgnoreCase
    foreach ($protected in $ProtectedHomes) {
        $other = Get-CanonicalDirectory (Resolve-FullPath $protected)
        if ("$Path\".StartsWith("$other\", $comparison) -or "$other\".StartsWith("$Path\", $comparison)) {
            throw "Choose a separate development home. $Path overlaps the Port OS home at $other."
        }
    }
}

function Assert-PlainPath([string] $Path) {
    for ($parent = $Path; $parent; $parent = [IO.Path]::GetDirectoryName($parent)) {
        $item = Get-Item -LiteralPath $parent -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "The development home cannot use a reparse point at $parent."
        }
    }
}

function Assert-PlainTree([string] $Path) {
    $directories = [Collections.Generic.Stack[string]]::new()
    $directories.Push($Path)
    while ($directories.Count -gt 0) {
        foreach ($entry in [IO.Directory]::EnumerateFileSystemEntries($directories.Pop())) {
            $attributes = [IO.File]::GetAttributes($entry)
            if ($attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "The development home contains a reparse point at $entry."
            }
            if ($attributes -band [IO.FileAttributes]::Directory) {
                $directories.Push($entry)
            }
        }
    }
}

function Initialize-DevHome {
    # A junction must not redirect the ownership check, writes or reset.
    Assert-PlainPath $marker
    $owned = [IO.File]::Exists($marker) -and [IO.File]::ReadAllText($marker).Equals($markerText, [StringComparison]::OrdinalIgnoreCase)
    if ($owned) {
        Assert-PlainTree $devHome
    }
    if ($Reset -and [IO.Directory]::Exists($devHome)) {
        if (-not $owned) {
            throw "Cannot reset $devHome without its wifedive development home marker."
        }
        $daemon = Invoke-Portos -Command @('--no-ephemeral', 'status') -Allowed @(0, 4)
        if ($daemon -eq 0) {
            throw "Stop the tray and run portos --home `"$devHome`" stop before resetting."
        }
        Write-Host "Resetting $devHome"
        [IO.Directory]::Delete($devHome, $true)
        $owned = $false
    }
    if (-not $owned) {
        if ([IO.Directory]::Exists($devHome) -and (Get-ChildItem -LiteralPath $devHome -Force | Select-Object -First 1)) {
            throw "Choose an empty directory or a wifedive development home. Found existing files in $devHome."
        }
        [void] [IO.Directory]::CreateDirectory($devHome)
        [IO.File]::WriteAllText($marker, $markerText)
    }
    if (Test-Path -LiteralPath (Join-Path $devHome 'layout.toml')) {
        throw "The development home needs the standard directory layout at $devHome."
    }
    [void] (Invoke-Portos -Command @('init'))
}

function Stage-Release([string] $Crate, [string] $Plugin, [string[]] $Executables) {
    $source = Join-Path $repo "crates\$Crate\plugin"
    $release = Join-Path $staging $Plugin
    $bin = Join-Path $release 'bin'
    Write-Host "Plugin source: $source"
    Write-Host "Staged release: $release"
    [void] [IO.Directory]::CreateDirectory($bin)
    foreach ($item in Get-ChildItem -LiteralPath $source -Force) {
        Write-Host "Copy $($item.FullName) -> $(Join-Path $release $item.Name)"
        Copy-Item -LiteralPath $item.FullName -Destination $release -Recurse
    }
    foreach ($exe in $Executables) {
        $executable = Join-Path $build $exe
        $destination = Join-Path $bin $exe
        Write-Host "Copy $executable -> $destination"
        Copy-Item -LiteralPath $executable -Destination $destination
    }
    return $release
}

function Get-ReleaseFileHash([string] $Path) {
    $stream = [IO.File]::OpenRead($Path)
    $sha256 = [Security.Cryptography.SHA256]::Create()
    try {
        return [Convert]::ToBase64String($sha256.ComputeHash($stream))
    } finally {
        $sha256.Dispose()
        $stream.Dispose()
    }
}

function Install-Wifedive([string] $Release, [string] $Installed) {
    # Keep an identical installed release in place, including when its worker is running.
    foreach ($relative in @('plugin.toml', 'config.schema.json', 'bin\portos-skydive-worker.exe')) {
        $copy = Join-Path $Installed $relative
        $source = Join-Path $Release $relative
        if (-not [IO.File]::Exists($copy) -or (Get-ReleaseFileHash $copy) -cne (Get-ReleaseFileHash $source)) {
            [void] (Invoke-Portos -Command @('plugin', 'install', '--from', $Release, '--force'))
            return
        }
    }
}

function Install-DevMsi {
    $output = Join-Path $target 'wifedive-dev-msi'
    # The packager writes the MSI path to stdout and status messages to stderr.
    $ErrorActionPreference = 'Continue'
    $msi = & python (Join-Path $repo 'scripts\package_msi.py') --target-dir $target --profile $BuildProfile --out $output --manufacturer 'Port OS Development'
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -ne 0 -or -not $msi -or -not [IO.File]::Exists($msi)) {
        throw "Could not build the dev MSI (packager exit $code)."
    }

    $uninstall = "msiexec.exe /x `"$msi`""
    Write-Host "Installing per user: $msi"
    $installer = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\msiexec.exe') `
        -ArgumentList @('/i', "`"$msi`"", '/passive', '/norestart', 'LAUNCH=0') -Wait -PassThru
    if ($installer.ExitCode -eq 3010) {
        Write-Host 'Restart Windows, then open Port OS from the Start menu.'
    } elseif ($installer.ExitCode -ne 0) {
        throw "Windows Installer exited $($installer.ExitCode)."
    } elseif (-not $NoLaunch) {
        $installedTray = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Programs\PortOS\portos-tray.exe'
        Start-Process -FilePath $installedTray -ArgumentList '--setup'
    }
    Write-Host "Uninstall: $uninstall"
}

$repo = Split-Path -Parent $PSScriptRoot
$target = Join-Path $repo 'target'
if ($env:CARGO_TARGET_DIR) {
    $target = Resolve-FullPath $env:CARGO_TARGET_DIR
}
if ($Msi) {
    if ($PSBoundParameters.ContainsKey('DevHomePath') -or $Reset) {
        throw '-Home and -Reset apply to the separate development home only.'
    }
    Install-DevMsi
    return
}

$requested = Resolve-FullPath $DevHomePath
Assert-PlainPath $requested
$devHome = Get-CanonicalDirectory $requested
$localData = [Environment]::GetFolderPath('LocalApplicationData', 'DoNotVerify')
$protectedHomes = @()
if ($localData) {
    $protectedHomes += Join-Path $localData 'PortOS'
}
# Keep the known folder protected even when the process redirects LOCALAPPDATA.
if ($env:LOCALAPPDATA -and $env:LOCALAPPDATA -ne $localData) {
    $protectedHomes += Join-Path $env:LOCALAPPDATA 'PortOS'
}
if ($protectedHomes.Count -eq 0) {
    throw 'Could not locate the default Port OS home.'
}
if ($env:PORTOS_HOME) {
    $protectedHomes += $env:PORTOS_HOME
}
Assert-SeparateHome $devHome $protectedHomes
if ($devHome -eq [IO.Path]::GetPathRoot("$devHome\").TrimEnd('\')) {
    throw "Choose a development directory below $devHome."
}

$build = Join-Path $target $BuildProfile
$portos = Join-Path $build 'portos.exe'
$tray = Join-Path $build 'portos-tray.exe'
$marker = Join-Path $devHome '.wifedive-dev-home'
$markerText = "Port OS wifedive development home v1`n$devHome`n"
$staging = Join-Path $devHome ("wifedive-dev-" + [guid]::NewGuid().ToString('N'))
$instances = Join-Path $devHome 'config\instances.d'
$droid = Join-Path $instances 'agent.toml'
$wifedive = Join-Path $instances 'wifedive.toml'

Write-Host "Development home: $devHome"
Write-Host "Marker: $marker"
Write-Host "Build: $build"
$executables = @('portos.exe', 'portos-agent-worker.exe', 'portos-avatar.exe', 'portos-skydive-worker.exe')
if (-not $NoLaunch) {
    $executables += 'portos-tray.exe'
}
foreach ($exe in $executables) {
    $path = Join-Path $build $exe
    Write-Host "Executable: $path"
    if (-not [IO.File]::Exists($path)) {
        throw "Missing $path. Run cargo build --workspace for the selected profile."
    }
}

Initialize-DevHome
Write-Host "Staging: $staging"
try {
    Write-Host "Config: $(Join-Path $devHome 'config\portos.toml')"
    [void] (Invoke-Portos -Command @('config', 'enable-dev-plugins'))
    $agentRelease = Stage-Release 'portos-agent' 'agent' @('portos-agent-worker.exe', 'portos-avatar.exe')
    $wifediveRelease = Stage-Release 'portos-skydive' 'wifedive' @('portos-skydive-worker.exe')
    Write-Host "Installed agent: $(Join-Path $devHome 'plugins\agent\0.1.0')"
    $wifediveInstalled = Join-Path $devHome 'plugins\wifedive\0.1.0'
    Write-Host "Installed wifedive: $wifediveInstalled"
    $setup = Invoke-Portos -Command @('agent', 'setup', '--from', $agentRelease) -Allowed @(0, 69)
    if ($setup -eq 69) {
        Write-Host 'Codex was unavailable in the agent doctor. Setup will show the sign-in requirements.'
    }
    Install-Wifedive $wifediveRelease $wifediveInstalled
    Write-Host "Droid instance: $droid"
    [void] (Invoke-Portos -Command @('instances', 'update', 'agent', '--config', '{\"voice\":\"wifedive\"}', '--merge'))
    Write-Host "Wifedive instance: $wifedive"
    if (-not [IO.File]::Exists($wifedive)) {
        [void] (Invoke-Portos -Command @('instances', 'create', 'wifedive', '--plugin', 'wifedive', '--version', '0.1.0'))
    }
    [void] (Invoke-Portos -Command @('config', 'validate'))
} finally {
    if ([IO.Directory]::Exists($staging)) {
        [IO.Directory]::Delete($staging, $true)
    }
}

if (-not $NoLaunch) {
    Start-Process -FilePath $tray -ArgumentList @('--home', "`"$devHome`"", '--setup')
    Write-Host 'Finish setup, including Your screen, then click the droid or Talk.'
    Write-Host "Or type: & `"$portos`" --home `"$devHome`" wifedive say `"...`""
}
