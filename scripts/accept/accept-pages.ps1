<#
.SYNOPSIS
  Built-in pages on a real window: the five list rows open their own page, and both the
  back button and Esc return to the list. The top-level Hanzi tab opens directly.

.DESCRIPTION
  P5 removed the Lua runtime together with the plugin-page acceptance suites. Page logic is
  covered by core unit tests (crates/core/src/panels/tests.rs); this is the window-level leg:
    * clicking row i of the built-in page list opens page i     (log: "<id> view_open=1")
    * the back button on that page returns to the list          (log: "<id> reason=back")
    * Esc on an open page returns to the list                   (log: "<id> reason=esc")
  Assertions read the app's own tracing log (focusflow.log): the ASCII tails above name
  the page, so this file stays ASCII-only (see README pitfall 3).

  Runs with FOCUSFLOW_INSTANCE_SUFFIX so an installed instance may keep running: Stop-App
  only ever kills the exe path given here, never the user's copy.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\accept\accept-pages.ps1
#>
param(
    [string]$Exe = '',
    [string]$WorkDir = ''
)

. "$PSScriptRoot\accept-lib.ps1"

if (-not $Exe) { $Exe = Get-DefaultExe }
if (-not $WorkDir) { $WorkDir = Join-Path (Get-RepoRoot) 'target\accept\pages' }
$app = Join-Path $WorkDir 'app'
$logPath = Join-Path $WorkDir 'focusflow.log'

# Client pixels at 100% DPI. The list rows come from builtin_page_rect(1200, 164, i):
#   left=32, top=188+i*46, height=42  -> row centre (600, 209+i*46)
# The back button on an open page is rect(32, 132, 64, 24) -> centre (64, 144).
function Page-RowY([int]$Index) { return 209 + $Index * 46 }
function Click-PageRow([IntPtr]$Hwnd, [int]$Index) {
    [FF]::ClickWindow($Hwnd, 600, (Page-RowY $Index), 1)
    Start-Sleep -Milliseconds 450
}
function Click-Back([IntPtr]$Hwnd) {
    [FF]::ClickWindow($Hwnd, 64, 144, 1)
    Start-Sleep -Milliseconds 450
}
function Log-Lines([string]$Path) {
    if (Test-Path $Path) { @(Get-Content $Path -Encoding UTF8) } else { @() }
}
function Log-Count([string]$Path, [string]$Needle) {
    return @(Log-Lines $Path | Where-Object { $_.Contains($Needle) }).Count
}

Stop-App $Exe
# This suite does not exercise hotkeys. Turn them off so it can coexist with an installed
# instance without competing for the same global combinations (whose failure lines would
# otherwise trip the final no-error check as a false red).
New-AppDir $app @('[collector]', 'enabled = false', '[floating]', 'enabled = false', '[hotkey]', 'enabled = false')
Remove-Item $logPath -ErrorAction SilentlyContinue

$p = Start-App $Exe $app $WorkDir @{ 'FOCUSFLOW_NO_GLASS' = '1'; 'FOCUSFLOW_INSTANCE_SUFFIX' = 'acceptpages' }
$h = Wait-Window $p.Id
Check 'main window appears' ($h -ne [IntPtr]::Zero) (Get-Blocker)
if ($h -eq [IntPtr]::Zero) { Stop-App $Exe; Show-Summary }
Start-Sleep -Milliseconds 1200

Click-ViewTab $h $VIEW_PLUGINS
Start-Sleep -Milliseconds 400

$ids = @('pomodoro', 'scheduler', 'accounting', 'edge_history', 'scripts')
for ($i = 0; $i -lt $ids.Count; $i++) {
    $id = $ids[$i]
    $openBefore = Log-Count $logPath "$id view_open=1"
    $backBefore = Log-Count $logPath "$id reason=back"
    Click-PageRow $h $i
    $openAfter = Log-Count $logPath "$id view_open=1"
    $last = @(Log-Lines $logPath | Select-Object -Last 1) -join ''
    Check "row $i opens $id" ($openAfter -gt $openBefore) ("opened=" + $openAfter + " last=" + $last)
    if ($openAfter -gt $openBefore) {
        Click-Back $h
        $backAfter = Log-Count $logPath "$id reason=back"
        Check "the back button returns to the list from $id" ($backAfter -gt $backBefore) ("before=$backBefore after=$backAfter")
    }
}

# Esc leg: open row 1 again, press Esc, expect "<id> reason=esc".
$openBefore = Log-Count $logPath 'scheduler view_open=1'
$escBefore = Log-Count $logPath 'scheduler reason=esc'
Click-PageRow $h 1
Check 'reopening a page from the list works' ((Log-Count $logPath 'scheduler view_open=1') -gt $openBefore) ''
[void][FF]::PostMessage($h, 0x0100, [IntPtr]0x1B, [IntPtr]::Zero)
Start-Sleep -Milliseconds 500
Check 'Esc returns to the list' ((Log-Count $logPath 'scheduler reason=esc') -gt $escBefore) ''

# Hanzi is no longer a row in the built-in list: it is a primary top tab (view 5).
$hanziBefore = Log-Count $logPath '5 at (476,97)'
Click-ViewTab $h $VIEW_HANZI
Check 'top-level Hanzi tab opens directly' ((Log-Count $logPath '5 at (476,97)') -gt $hanziBefore) ''

[void][FF]::PostMessage($h, 0x8009, [IntPtr]::Zero, [IntPtr]::Zero)
$sw = [Diagnostics.Stopwatch]::StartNew()
while (-not $p.HasExited -and $sw.Elapsed.TotalMilliseconds -lt 8000) { Start-Sleep -Milliseconds 120 }
if (-not $p.HasExited) { Stop-App $Exe }
$log = @(Log-Lines $logPath)
Check 'no error lines in the app log' (-not (@($log) -match "(?i)error|$(Get-FailWord)")) ''

Show-Summary
