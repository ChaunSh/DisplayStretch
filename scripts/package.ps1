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
            @('LICENSE', 'LICENSE.txt')
        )
        foreach ($pair in $files) {
            $file = Join-Path $testDir $pair[1]
            if ((Get-FileHash -LiteralPath $pair[0]).Hash -ne (Get-FileHash -LiteralPath $file).Hash) {
                throw "Package mismatch: $file"
            }
        }
        Write-Host "Verified release binary and license in $testDir"
    }
    $hash = (Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256).Hash
    "$hash  $($setup.Name)" | Set-Content -LiteralPath "$($setup.FullName).sha256" -Encoding ascii
    Write-Host "$($setup.FullName)  SHA256 $hash"
} finally {
    Pop-Location
}
