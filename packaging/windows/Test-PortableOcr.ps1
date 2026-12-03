# Exercise the packaged executables from an unrelated working directory.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Package, [switch]$CheckGui)
$ErrorActionPreference = 'Stop'
$Package = (Resolve-Path $Package).Path
$Cli = Join-Path $Package 'pdfcraft-cli.exe'
foreach ($File in @('tesseract.exe','tesseract-licences/tesseract.txt','tessdata/ATTRIBUTION.txt','tessdata/kor.traineddata','tessdata/eng.traineddata','tessdata/kor.traineddata.LICENCE.txt','tessdata/eng.traineddata.LICENCE.txt')) {
  if (!(Test-Path -LiteralPath (Join-Path $Package "models/$File") -PathType Leaf)) { throw "Missing OCR package file: $File" }
}
$Work = Join-Path ([IO.Path]::GetTempPath()) ("pdfcraft-ocr-test-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $Work | Out-Null
$PreviousModels = $env:PDFCRAFT_MODELS
$PreviousTessdata = $env:TESSDATA_PREFIX
$env:PDFCRAFT_MODELS = $null
$env:TESSDATA_PREFIX = $null

function Invoke-Script([array]$Steps) {
  ConvertTo-Json -InputObject $Steps -Depth 8 | Set-Content steps.json -Encoding utf8
  $Result = & $Cli run --root $Work --script steps.json
  if ($LASTEXITCODE) { throw 'Portable OCR CLI script failed.' }
  $Result
}

function Assert-Searchable([string]$Path, [string]$Word) {
  $Found = Invoke-Script @(
    @{ tool = 'doc_open'; args = @{ path = $Path } },
    @{ tool = 'text_find'; args = @{ doc = 1; query = $Word } }
  )
  $MatchResult = (($Found -join "`n") -split '\r?\n(?=\{)', 2)[1] | ConvertFrom-Json
  if ($MatchResult.count -lt 1) { throw "Saved scan $Path lacks searchable text '$Word'." }
}

function Invoke-Ui([string]$Method, [string[]]$Arguments = @()) {
  $Result = & $Cli ui --control $Control $Method @Arguments
  if ($LASTEXITCODE) { throw "Portable OCR GUI command failed: $Method" }
  ($Result -join "`n") | ConvertFrom-Json
}

function Wait-OcrWidget([string]$Label, [string]$Role = 'Button') {
  $Deadline = [DateTime]::UtcNow.AddSeconds(15)
  do {
    $Widget = (Invoke-Ui inspect @("query=$Label", "role=$Role")).widgets |
      Where-Object { ($_.label -eq $Label -or $_.value -eq $Label) -and $_.enabled -and $_.clickable } |
      Select-Object -Last 1
    if ($Widget) { return $Widget }
    Start-Sleep -Milliseconds 250
  } while ([DateTime]::UtcNow -lt $Deadline)
  Write-Host (Invoke-Ui state | ConvertTo-Json -Depth 8)
  Write-Host (Invoke-Ui inspect @('role=ComboBox') | ConvertTo-Json -Depth 8)
  throw "OCR dialog has no enabled $Role with label or value '$Label'."
}

function Click-OcrWidget([string]$Label, [string]$Role = 'Button') {
  $Widget = Wait-OcrWidget $Label $Role
  $Id = ConvertTo-Json -InputObject ([string]$Widget.id) -Compress
  Invoke-Ui click @("id=$Id") | Out-Null
}

Push-Location $Work
try {
  $Status = (& $Cli run ocr_status | Out-String) | ConvertFrom-Json
  if ($LASTEXITCODE -or !$Status.available) { throw 'Portable OCR could not discover its bundled models.' }
  foreach ($Code in @('en','ko','ko+en')) {
    if ($Code -notin $Status.languages.code) { throw "Portable OCR language missing: $Code" }
  }

  foreach ($Case in @(
    @{ Language = 'en'; Words = @('HELLO', 'WORLD') },
    @{ Language = 'ko'; Words = @('대한민국') },
    @{ Language = 'ko+en'; Words = @('대한민국', 'HELLO') }
  )) {
    Invoke-Script @(
      @{ tool = 'doc_create'; args = @{ from = 'blank'; width = 420; height = 150 } },
      @{ tool = 'page_add_text'; args = @{ doc = 1; page = 1; at = @(30, 42); width = 360; size = 32; text = $Case.Words -join ' ' } },
      @{ tool = 'page_render'; args = @{ doc = 1; page = 1; dpi = 150 }; out = 'scan.png' },
      @{ tool = 'doc_create'; args = @{ from = 'images'; paths = @('scan.png'); dpi = 150 } },
      @{ tool = 'doc_save'; args = @{ doc = 2; path = 'scan.pdf'; full = $true } },
      @{ tool = 'page_render'; args = @{ doc = 2; page = 1; dpi = 150 }; out = 'before.png' },
      @{ tool = 'ocr_recognize'; args = @{ doc = 2; language = $Case.Language } },
      @{ tool = 'doc_save'; args = @{ doc = 2 } },
      @{ tool = 'doc_close'; args = @{ doc = 2 } },
      @{ tool = 'doc_open'; args = @{ path = 'scan.pdf' } },
      @{ tool = 'page_render'; args = @{ doc = 3; page = 1; dpi = 150 }; out = 'after.png' }
    ) | Out-Host
    if ((Get-FileHash before.png).Hash -ne (Get-FileHash after.png).Hash) {
      throw "OCR changed the rendered scan: $($Case.Language)"
    }
    foreach ($Word in $Case.Words) { Assert-Searchable 'scan.pdf' $Word }
    Write-Output "PASS: $($Case.Language) OCR, saved PDF search, and identical scan rendering."

  }

  if ($CheckGui) {
    Invoke-Script @(
      @{ tool = 'doc_create'; args = @{ from = 'images'; paths = @('scan.png'); dpi = 150 } },
      @{ tool = 'doc_save'; args = @{ doc = 1; path = 'gui-scan.pdf'; full = $true } }
    ) | Out-Host
    $Control = Join-Path $Work 'control.json'
    $Scan = Join-Path $Work 'gui-scan.pdf'
    $App = Start-Process (Join-Path $Package 'pdfcraft.exe') -ArgumentList @("`"$Scan`"", '--new-window', '--control', "`"$Control`"") -PassThru
    for ($Try = 0; $Try -lt 60; $Try++) {
      if ($App.HasExited) { throw 'Portable GUI exited before the OCR test.' }
      if ((Test-Path $Control) -and (Invoke-Ui state).documents.path -contains $Scan) { break }
      Start-Sleep -Seconds 1
    }
    if ($Try -eq 60) { throw 'Portable GUI did not open the scan.' }
    Invoke-Ui set @('key=language', 'value=ko') | Out-Null
    Invoke-Ui command @('id=ocr.recognize') | Out-Null
    Click-OcrWidget 'English' 'ComboBox'
    Click-OcrWidget '한국어'
    Wait-OcrWidget '한국어' 'ComboBox' | Out-Null
    Click-OcrWidget '텍스트 인식'
    for ($Try = 0; $Try -lt 60; $Try++) {
      if ((Invoke-Ui state).notice -match '단어 [1-9]') { break }
      Start-Sleep -Seconds 1
    }
    if ($Try -eq 60) { throw 'Korean OCR did not complete in the packaged GUI.' }
    Invoke-Ui command @('id=file.save') | Out-Null
    Invoke-Ui quit | Out-Null
    if (!$App.WaitForExit(15000) -or $App.ExitCode -ne 0) { throw 'Portable GUI did not exit cleanly.' }
    Assert-Searchable 'gui-scan.pdf' '대한민국'
    Write-Output 'PASS: Korean GUI language selection, OCR, save and reopen search.'
  }
  Write-Output 'PASS: packaged OCR loaded and read English, Korean and mixed scans. Saved text is searchable and the scan renders identically.'
} finally {
  if ($App -and !$App.HasExited) { Stop-Process -Id $App.Id -Force }
  Pop-Location
  $env:PDFCRAFT_MODELS = $PreviousModels
  $env:TESSDATA_PREFIX = $PreviousTessdata
  Remove-Item -LiteralPath $Work -Recurse -Force
}
