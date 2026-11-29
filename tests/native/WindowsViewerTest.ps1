param([Parameter(Mandatory)][string]$Exe, [switch]$Scanned)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$fixture = if ($Scanned) { 'P15-scanned-text.pdf' } else { 'P01-simple.pdf' }
$pdf = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "../fixtures/$fixture")).Path
$process = Start-Process -FilePath (Resolve-Path -LiteralPath $Exe).Path -ArgumentList ('"' + $pdf + '"') -WindowStyle Hidden -PassThru
function MainWindow() {
    $root = [System.Windows.Automation.AutomationElement]::RootElement
    $byPid = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id)
    $byClass = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ClassNameProperty, 'WinUIDesktopWin32WindowClass')
    $match = $root.FindFirst([System.Windows.Automation.TreeScope]::Children, (New-Object System.Windows.Automation.AndCondition($byPid, $byClass)))
    if ($match) { return $match }
    if ($process.MainWindowHandle -ne 0) { return [System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle) }
    return $null
}
function Control([string]$id) {
    $window = MainWindow
    if (!$window) { return $null }
    $condition = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
    return $window.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
}
function WaitText([string]$expected) {
    $until = (Get-Date).AddMinutes(2)
    $ready = -join ([char]0x5B8C, [char]0x4E86)
    do {
        $process.Refresh()
        if ($process.HasExited) { throw "Viewer exited with code $($process.ExitCode)" }
        if ($process.MainWindowHandle -ne 0) {
            $translated = Control 'Translation'
            $status = Control 'TranslationStatus'
            if ($translated -and $status -and $status.Current.Name -eq $ready) {
                $text = $translated.GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern).DocumentRange.GetText(-1)
                if ($text -match $expected) { return $text.TrimEnd() }
            }
        }
        Start-Sleep -Milliseconds 100
    } while ((Get-Date) -lt $until)
    throw "Timed out waiting for page text"
}
function Click([string]$id) {
    (Control $id).GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
}
function WaitOcrMenuItem([switch]$Default) {
    $until = (Get-Date).AddSeconds(5)
    $window = MainWindow
    $itemType = New-Object System.Windows.Automation.PropertyCondition(
        [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
        [System.Windows.Automation.ControlType]::MenuItem)
    do {
        $pattern = if ($Default) { 'OcrLanguageDefault' } else { 'OcrLanguage-*' }
        $items = $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $itemType) |
            Where-Object { $_.Current.AutomationId -like $pattern }
        if ($items) { return $items }
        Start-Sleep -Milliseconds 50
    } while ((Get-Date) -lt $until)
    throw 'Timed out waiting for the OCR language menu'
}
try {
    $first = WaitText '3'
    if ($Scanned -and (Control 'Status').Current.Name -notmatch 'OCR') { throw 'Missing OCR status' }
    if ($first -notmatch '[\u3040-\u30ff]') { throw 'Expected a Japanese translation' }
    $range = (Control 'Translation').GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern).DocumentRange
    $range.MoveEndpointByRange([System.Windows.Automation.Text.TextPatternRangeEndpoint]::End, $range, [System.Windows.Automation.Text.TextPatternRangeEndpoint]::Start)
    $range.ExpandToEnclosingUnit([System.Windows.Automation.Text.TextUnit]::Character)
    Write-Output ("WinUI translation font: " + $range.GetAttributeValue([System.Windows.Automation.TextPattern]::FontNameAttribute))
    $ocr = Control 'OcrSwitch'
    $bounds = $ocr.Current.BoundingRectangle
    $heading = (Control 'TranslationHeading').Current.BoundingRectangle
    if ($bounds.Left -lt $heading.Right -or $bounds.Top -ge $heading.Bottom -or $bounds.Bottom -le $heading.Top) {
        throw 'OCR switch must be on the right of the translation heading'
    }
    $toggle = $ocr.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern)
    if (Control 'OcrLanguage') { throw 'Language selector must be hidden when OCR is off' }
    $toggle.Toggle()
    $null = WaitText '3'
    if ((Control 'Status').Current.Name -notmatch 'OCR') { throw 'OCR did not read the current page' }
    $language = Control 'OcrLanguage'
    $label = (Control 'OcrLanguageLabel').Current.Name
    $english = -join ([char]0x82F1, [char]0x8A9E)
    if ($Scanned -and $label -ne $english) { throw "Expected English as the scanned source language, got $label" }
    if ($language.Current.BoundingRectangle.Right -gt $bounds.Left -or !$label) {
        throw 'OCR language must be visible to the left of the switch'
    }
    Click 'OcrLanguage'
    $options = WaitOcrMenuItem
    $option = $options | Where-Object { $_.Current.Name -ne $label } | Select-Object -First 1
    if (!$option) { $option = $options | Select-Object -First 1 }
    if (!$option) { throw 'The OCR language menu has no available language' }
    $selectedName = $option.Current.Name
    $option.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $null = WaitText '.'
    if ((Control 'OcrLanguageLabel').Current.Name -ne $selectedName -or (Control 'Status').Current.Name -notmatch 'OCR') {
        throw 'Selecting a language did not update the recognizer'
    }
    Click 'OcrLanguage'
    (WaitOcrMenuItem -Default).GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $null = WaitText '3'
    if ((Control 'OcrLanguageLabel').Current.Name -ne $label) { throw 'Default OCR language was not restored' }
    Write-Output ("WinUI OCR language selection passed: " + $label + " -> " + $selectedName + " -> " + $label)
    $toggle.Toggle()
    if ((WaitText '3') -ne $first) { throw 'Original reading was not restored' }
    Click 'Next'
    $null = WaitText '12'
    Click 'Previous'
    if ((WaitText '3') -ne $first) { throw 'Revisited page differs' }
    $viewer = Control 'Translation'
    $value = $viewer.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
    if (!$value.Current.IsReadOnly) { throw 'Translation is editable' }
    if (Control 'SourceMode') { throw 'Unexpected source toggle' }
    $zoom = (Control 'ZoomPercent').Current.BoundingRectangle
    $pageNumber = (Control 'PageNumber').Current.BoundingRectangle
    if ($zoom.Left -le $pageNumber.Right -or [Math]::Abs($zoom.Top - $pageNumber.Top) -gt 10) {
        throw 'Zoom and page number are in different rows'
    }
    Write-Output 'WinUI displayed both read-only translations and placed the zoom alongside the page number.'
} finally {
    if (!$process.HasExited) { $null = $process.CloseMainWindow(); $null = $process.WaitForExit(10000) }
}
