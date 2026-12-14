# Measures what the service costs while the machine rests and while it builds, on one runner.
# Usage: measure.ps1 <folder with the executables> <minutes of each phase> <csv to write>
param([string]$Programs, [int]$Minutes, [string]$Report)
$ErrorActionPreference = 'Stop'
$suffix = if ($IsWindows) { '.exe' } else { '' }
$cores = [Environment]::ProcessorCount
$service = Start-Process (Join-Path $Programs "hostspire$suffix") -ArgumentList 'run' -PassThru -RedirectStandardOutput run.out -RedirectStandardError run.err
Start-Sleep -Seconds 60
$rows = @()
foreach ($phase in 'rest', 'build') {
  $builder = $null
  if ($phase -eq 'build') {
    $builder = Start-Process pwsh -ArgumentList '-NoProfile', '-Command', 'while ($true) { cargo clean -q; cargo build --workspace --locked }' -PassThru -RedirectStandardOutput build.out -RedirectStandardError build.err
  }
  $service.Refresh()
  $before = $service.TotalProcessorTime.TotalSeconds
  $began = Get-Date
  $private = @(); $resident = @(); $handles = @()
  while (((Get-Date) - $began).TotalMinutes -lt $Minutes) {
    Start-Sleep -Seconds 5
    $service.Refresh()
    if ($service.HasExited) { Get-Content run.err; throw 'the service ended' }
    $private += $service.PrivateMemorySize64; $resident += $service.WorkingSet64; $handles += $service.HandleCount
  }
  $spent = $service.TotalProcessorTime.TotalSeconds - $before
  $seconds = ((Get-Date) - $began).TotalSeconds
  if ($builder) { $builder.Kill($true) }
  $rows += [pscustomobject]@{
    phase = $phase; seconds = [int]$seconds; cores = $cores
    cpu_percent_of_machine = [math]::Round(100 * $spent / $seconds / $cores, 4)
    cpu_percent_of_core = [math]::Round(100 * $spent / $seconds, 3)
    private_mb_max = [math]::Round(($private | Measure-Object -Maximum).Maximum / 1MB, 1)
    resident_mb_max = [math]::Round(($resident | Measure-Object -Maximum).Maximum / 1MB, 1)
    handles_max = ($handles | Measure-Object -Maximum).Maximum
  }
}
$rows | Format-Table -AutoSize | Out-String -Width 200
$rows | Export-Csv $Report -NoTypeInformation
$service.Kill($true)
