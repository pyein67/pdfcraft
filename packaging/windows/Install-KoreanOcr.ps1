# Stage the OCR engine and unmodified, hash-verified models for the Korean x64 package.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Output)
$ErrorActionPreference = 'Stop'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$Models = Join-Path (Resolve-Path $Output).Path 'models'
$Data = Join-Path $Models 'tessdata'
$Work = Join-Path ([IO.Path]::GetTempPath()) ("pdfcraft-vcpkg-" + [guid]::NewGuid().ToString('N'))
$Revision = '74e6536215718009aae747d86d84b78376bf9e09'

function Invoke-Checked([scriptblock]$Command) {
  & $Command
  if ($LASTEXITCODE -ne 0) { throw "Command failed (exit $LASTEXITCODE): $Command" }
}

Push-Location $Repo
try {
  Invoke-Checked { cargo +1.95.0 run --locked --profile low-disk -p xtask -- korean-ocr-models $Data }

  Invoke-Checked { git init --quiet $Work }
  Invoke-Checked { git -C $Work fetch --quiet --depth 1 https://github.com/microsoft/vcpkg.git $Revision }
  Invoke-Checked { git -C $Work checkout --quiet --detach FETCH_HEAD }
  Invoke-Checked { & (Join-Path $Work 'bootstrap-vcpkg.bat') -disableMetrics }
  if ($env:PDFCRAFT_VCPKG_CACHE) {
    New-Item -ItemType Directory -Force $env:PDFCRAFT_VCPKG_CACHE | Out-Null
    $env:VCPKG_BINARY_SOURCES = "clear;files,$env:PDFCRAFT_VCPKG_CACHE,readwrite"
  }
  Invoke-Checked { & (Join-Path $Work 'vcpkg.exe') install 'tesseract[core]:x64-windows-static' }

  $Installed = Join-Path $Work 'installed/x64-windows-static'
  Copy-Item (Join-Path $Installed 'tools/tesseract/tesseract.exe') $Models -Force
  $Notices = Join-Path $Models 'tesseract-licences'
  New-Item -ItemType Directory -Force $Notices | Out-Null
  Get-ChildItem (Join-Path $Installed 'share') -Directory | ForEach-Object {
    $Copyright = Join-Path $_.FullName 'copyright'
    if (Test-Path $Copyright) { Copy-Item $Copyright (Join-Path $Notices "$($_.Name).txt") -Force }
  }
  if (!(Test-Path (Join-Path $Notices 'tesseract.txt'))) { throw 'Tesseract copyright file is missing.' }
  "Tesseract built from the vcpkg port at https://github.com/microsoft/vcpkg/tree/$Revision/ports/tesseract" |
    Set-Content (Join-Path $Notices 'BUILD-SOURCE.txt') -Encoding utf8
} finally {
  Pop-Location
  if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
}
