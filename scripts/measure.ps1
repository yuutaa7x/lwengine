param([int]$Seconds = 20)
$ErrorActionPreference = "Stop"
$exe = "C:\My Files\Project\lwengine\target\release\lwed.exe"
Get-Process lwed -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
$p = Start-Process -FilePath $exe -PassThru
Start-Sleep -Seconds 3
$pattern = "pid_$($p.Id)_*"
$read = {
    $pr = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
    if (-not $pr) { return $null }
    $pr.Refresh()
    $gpu = (Get-Counter '\GPU Process Memory(*)\Local Usage' -ErrorAction SilentlyContinue).CounterSamples |
        Where-Object { $_.InstanceName -like $pattern } | Measure-Object CookedValue -Sum
    [pscustomobject]@{
        ws    = [int]($pr.WorkingSet64 / 1MB)
        gpu   = [int]($gpu.Sum / 1MB)
        cpu   = $pr.TotalProcessorTime.TotalSeconds
    }
}
$start = & $read
Start-Sleep -Seconds $Seconds
$end = & $read
if (-not $start -or -not $end) { "process exited"; exit 1 }
"RSS={0} MB  VRAM(process)={1} MB  CPU={2:N1}% of one core" -f `
    $end.ws, $end.gpu, (($end.cpu - $start.cpu) / $Seconds * 100)
Stop-Process -Id $p.Id -Force
