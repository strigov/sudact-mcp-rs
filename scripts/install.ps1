# sudact-mcp-rs installer for Windows: server autostart for ChatGPT and other
# clients that connect through a tunnel (docs/chatgpt.md).
#
#   irm https://github.com/strigov/sudact-mcp-rs/releases/latest/download/install.ps1 | iex
#
# Arguments for `sudact-mcp-rs service install` (for example --tunnel ngrok):
#
#   & ([scriptblock]::Create((irm .../install.ps1))) --tunnel ngrok
#   $env:SUDACT_INSTALL_ARGS = '--tunnel ngrok'; irm .../install.ps1 | iex
#
# or run `sudact-mcp-rs service install --tunnel ngrok` afterwards in the same
# window: the installer puts the program on PATH.
#
# Downloads the Windows archive of the release, checks it against SHA256SUMS,
# runs `sudact-mcp-rs.exe service install` (copies the program to
# %LOCALAPPDATA%\Programs\sudact-mcp-rs, registers a logon task, starts the
# server, prints the connector link) and adds that folder to the user PATH.
# Running it again updates the server; settings are kept.
#
# ASCII only: Windows PowerShell 5.1 reads a downloaded script without a
# charset as ISO-8859-1. Russian messages come from sudact-mcp-rs.exe itself.
#
# The version is filled in at release (.github/workflows/release.yml).
# Environment: SUDACT_RELEASE_BASE_URL (mirror), SUDACT_VERSION (not a release copy).

# No param() block: a plain script passes `--tunnel ngrok` through $args as is,
# while an advanced one would try to bind `--tunnel` as its own parameter.
$ServiceArgs = @($args)
if ($ServiceArgs.Count -eq 0 -and $env:SUDACT_INSTALL_ARGS) {
    $ServiceArgs = @($env:SUDACT_INSTALL_ARGS -split '\s+' | Where-Object { $_ -ne '' })
}

& {
    param([string[]]$ServiceArgs)
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $version = '@VERSION@'
    if ($version.StartsWith('@')) { $version = $env:SUDACT_VERSION }
    if (-not $version -or $version -notmatch '^[0-9A-Za-z.+-]+$') {
        throw 'sudact: unknown version; download install.ps1 from the release page or set SUDACT_VERSION'
    }

    $arch = $env:PROCESSOR_ARCHITEW6432
    if (-not $arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
    $build = [int](Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion').CurrentBuildNumber
    if ($build -lt 10240) { throw 'sudact: Windows 10 or newer is required' }
    if ($arch -eq 'ARM64') {
        if ($build -lt 22000) { throw 'sudact: Windows 10 on ARM cannot run x64 programs; Windows 11 is required' }
    } elseif ($arch -ne 'AMD64') {
        throw "sudact: $arch is not supported; a 64-bit Windows is required"
    }

    $target = 'x86_64-pc-windows-msvc'
    $name = "sudact-mcp-rs-$version-$target"
    $zip = "$name.zip"
    $base = $env:SUDACT_RELEASE_BASE_URL
    if (-not $base) { $base = "https://github.com/strigov/sudact-mcp-rs/releases/download/v$version" }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('sudact-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Write-Host "sudact: downloading $zip (version $version)"
        try {
            Invoke-WebRequest -UseBasicParsing -TimeoutSec 120 -Uri "$base/SHA256SUMS" -OutFile "$tmp\SHA256SUMS"
            Invoke-WebRequest -UseBasicParsing -TimeoutSec 600 -Uri "$base/$zip" -OutFile "$tmp\$zip"
        } catch {
            throw "sudact: download from $base failed ($($_.Exception.Message)); check that the VPN lets github.com and githubusercontent.com through"
        }

        $expected = $null
        foreach ($line in Get-Content -LiteralPath "$tmp\SHA256SUMS") {
            $parts = $line -split '\s+', 2
            if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $zip) { $expected = $parts[0]; break }
        }
        if (-not $expected) { throw "sudact: SHA256SUMS has no line for $zip" }
        $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath "$tmp\$zip").Hash
        if ($actual -ne $expected) { throw "sudact: checksum of $zip does not match; nothing installed" }

        Unblock-File -LiteralPath "$tmp\$zip"
        Expand-Archive -LiteralPath "$tmp\$zip" -DestinationPath "$tmp\x" -Force
        Get-ChildItem -LiteralPath "$tmp\x" -Recurse -File | Unblock-File
        $exe = "$tmp\x\$name\sudact-mcp-rs.exe"
        if (-not (Test-Path -LiteralPath $exe)) { throw "sudact: $zip has no $name\sudact-mcp-rs.exe" }

        $ok = $false
        try { & $exe --version | Out-Null; $ok = ($LASTEXITCODE -eq 0) } catch { $ok = $false }
        if (-not $ok) {
            throw 'sudact: Windows did not let sudact-mcp-rs.exe run. Smart App Control or an antivirus may block unsigned programs: Windows Security > App & browser control > Smart App Control.'
        }

        $a = @('service', 'install')
        if ($ServiceArgs.Count -gt 0) { $a += $ServiceArgs }
        & $exe @a
        if ($LASTEXITCODE -ne 0) { throw "sudact: service install failed (exit code $LASTEXITCODE)" }

        # User PATH, keeping REG_EXPAND_SZ entries intact. With --bin-dir the
        # program is where the user put it: PATH is left to them.
        if (@($ServiceArgs | Where-Object { $_ -like '--bin-dir*' }).Count -gt 0) {
            Write-Host 'sudact: --bin-dir given; PATH not changed'
            return
        }
        $dir = Join-Path $env:LOCALAPPDATA 'Programs\sudact-mcp-rs'
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
        try {
            $cur = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $parts = @($cur -split ';' | Where-Object { $_ -ne '' })
            if ($parts -notcontains $dir) {
                $key.SetValue('Path', (($parts + $dir) -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
                # Tell Explorer and new terminals that the environment changed.
                [Environment]::SetEnvironmentVariable('SUDACT_INSTALL_REFRESH', $null, 'User')
                Write-Host "sudact: $dir added to PATH (open a new terminal to use sudact-mcp-rs)"
            }
        } finally {
            $key.Close()
        }
        if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
} $ServiceArgs
