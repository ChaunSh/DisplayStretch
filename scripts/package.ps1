[CmdletBinding()]
param(
    [string] $Compiler = $env:ISCC,
    [switch] $Verify
)

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (-not $Compiler) {
        $Compiler = @(
            (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
            "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
            "$env:USERPROFILE\AppData\Local\Programs\Inno Setup 6\ISCC.exe"
            "$([Environment]::GetFolderPath('ProgramFilesX86'))\Inno Setup 6\ISCC.exe"
            "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
        ) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
    }
    if (-not $Compiler) { throw 'Install Inno Setup 6 or supply -Compiler path\to\ISCC.exe' }
    cargo build --release --locked --target-dir target
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
    $exe = Get-Item -LiteralPath 'target\release\displaystretch.exe'
    $version = $exe.VersionInfo.ProductVersion
    if (-not $version) { throw 'No ProductVersion in release binary' }
    & $Compiler /Qp 'scripts\installer.iss'
    if ($LASTEXITCODE -ne 0) { throw 'ISCC failed' }
    $setup = Get-Item -LiteralPath "dist\DisplayStretch-$version-windows-x64-Setup.exe"
    if ($Verify) {
        $testDir = Join-Path $PWD ("target\verify-" + [guid]::NewGuid().ToString('N'))
        $arguments = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /EXTRACTONLY=1 /DIR="' + $testDir + '"'
        $result = Start-Process -FilePath $setup.FullName -ArgumentList $arguments -WindowStyle Hidden -Wait -PassThru
        if ($result.ExitCode -ne 0) { throw "Package extraction failed ($($result.ExitCode))" }
        $files = @(
            @($exe.FullName, 'displaystretch.exe'),
            @('LICENSE', 'LICENSE.txt'),
            @('assets\vdd\LICENSE.txt', 'LICENSE-VirtualDisplayDriver.txt')
        )
        foreach ($pair in $files) {
            $file = Join-Path $testDir $pair[1]
            if ((Get-FileHash -LiteralPath $pair[0]).Hash -ne (Get-FileHash -LiteralPath $file).Hash) {
                throw "Package mismatch: $file"
            }
        }
        # Latin-1 maps each byte to a distinct character, so ordinal search
        # checks the original signed package bytes without text conversion.
        $encoding = [Text.Encoding]::GetEncoding(28591)
        $binary = $encoding.GetString([IO.File]::ReadAllBytes((Join-Path $testDir 'displaystretch.exe')))
        foreach ($name in @('MttVDD.inf', 'MttVDD.cat', 'MttVDD.dll', 'vdd_settings.xml')) {
            $asset = Get-Item -LiteralPath (Join-Path 'assets\vdd\x64' $name)
            $bytes = $encoding.GetString([IO.File]::ReadAllBytes($asset.FullName))
            if (-not $bytes.Length -or $binary.IndexOf($bytes, [StringComparison]::Ordinal) -lt 0) {
                throw "Embedded driver file missing or modified: $name"
            }
        }
        Write-Host "Verified release binary, embedded driver and both licenses in $testDir"
    }
    $hash = (Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256).Hash
    "$hash  $($setup.Name)" | Set-Content -LiteralPath "$($setup.FullName).sha256" -Encoding ascii
    Write-Host "$($setup.FullName)  SHA256 $hash"
} finally {
    Pop-Location
}
