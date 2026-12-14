[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Client,
    [Parameter(Mandatory)][string]$Peer,
    [string]$Wsl,
    [ValidateRange(3, 20)][int]$Samples = 5,
    [string]$Image = "memlink-native-ssh-proof:1.100.1",
    [string]$TargetVolume = "memlink-audit-target"
)

$ErrorActionPreference = "Stop"
$clientPath = (Resolve-Path -LiteralPath "$Client").Path
$repo = (Resolve-Path -LiteralPath "$PSScriptRoot/..").Path
$runId = "memlink-bench-" + [Guid]::NewGuid().ToString("N").Substring(0, 12)
$runDir = Join-Path "$repo" "target/$runId"
New-Item -ItemType Directory -Path "$runDir/results" -Force | Out-Null
$localName = "memlink-bench-local"
$remoteArgs = @("--on", $Peer)
if ($Wsl) { $remoteArgs += @("--wsl", $Wsl) }

$copyJob = @'
from pathlib import Path
from shutil import copyfile
import json
import socket
import sys
import time

start = time.monotonic_ns()
copyfile(sys.argv[1], "returned.bin")
elapsed = (time.monotonic_ns() - start) / 1_000_000
print(json.dumps({"host": socket.gethostname(), "job_ms": elapsed}))
'@
$encoding = [Text.UTF8Encoding]::new($false)
[IO.File]::WriteAllText((Join-Path "$runDir" "copy_job.py"), $copyJob, $encoding)
Copy-Item -LiteralPath "$PSScriptRoot/prove_compute.py" -Destination "$runDir/prove_compute.py"
$digests = @{}
$rng = [Security.Cryptography.RandomNumberGenerator]::Create()
try {
    foreach ($size in @(1, 8)) {
        $fixture = Join-Path "$runDir" "payload-$size.bin"
        $bytes = [byte[]]::new($size * 1MB)
        $rng.GetBytes($bytes)
        [IO.File]::WriteAllBytes("$fixture", $bytes)
        $digests[$size] = (Get-FileHash -LiteralPath "$fixture" -Algorithm SHA256).Hash
    }
} finally {
    $rng.Dispose()
}

function Invoke-TimedJob {
    param([string]$Node, [string[]]$JobArguments)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    # Capture native stderr without letting PowerShell 5.1 interrupt the process.
    $ErrorActionPreference = "Continue"
    if ($Node -eq "local") {
        $output = @(& docker exec --workdir "/bench" "$container" "/target/release/memlink" run --local --timeout-secs 20 @JobArguments 2>&1)
    } else {
        $output = @(& "$clientPath" run @remoteArgs --timeout-secs 20 @JobArguments 2>&1)
    }
    $code = $LASTEXITCODE
    $timer.Stop()
    if ($code -ne 0) { throw "$Node job exited $code. $($output -join [Environment]::NewLine)" }
    [pscustomobject]@{ milliseconds = $timer.ElapsedMilliseconds; output = @($output | ForEach-Object { "$_" }) }
}

$rows = [Collections.Generic.List[object]]::new()
$container = $null
Push-Location -LiteralPath "$runDir"
try {
    $container = docker run --detach --rm --name "$runId" --hostname "$localName" --network none --cpus 2 --memory 512m --cap-drop ALL --security-opt no-new-privileges --mount "type=bind,source=$runDir,target=/bench" --volume "${TargetVolume}:/target:ro" "$Image" sleep 900
    if ($LASTEXITCODE -ne 0 -or $container -notmatch '^[a-f0-9]{64}$') { throw "The local benchmark container did not start." }
    foreach ($sample in (1..$Samples)) {
        $order = if ($sample % 2 -eq 1) { @("local", "lan") } else { @("lan", "local") }
        foreach ($node in $order) {
            $timed = Invoke-TimedJob "$node" @("--", "/bin/true")
            $rows.Add([pscustomobject]@{ node=$node; job="noop"; sample=$sample; wall_ms=$timed.milliseconds; worker_ms=$null; bytes_each_way=0 })
            foreach ($size in @(1, 8)) {
                $inputName = "payload-$size.bin"
                $outputDir = "results/$node-copy-$size-$sample"
                $timed = Invoke-TimedJob "$node" @("--input", "$inputName", "--input", "copy_job.py", "--output", "returned.bin", "--out-dir", "$outputDir", "--", "python3", "copy_job.py", "$inputName")
                $returned = Get-Item -LiteralPath "$outputDir/returned.bin"
                $digest = (Get-FileHash -LiteralPath "$($returned.FullName)" -Algorithm SHA256).Hash
                $info = ($timed.output | Where-Object { $_.StartsWith("{") } | Select-Object -Last 1) | ConvertFrom-Json
                if ($returned.Length -ne $size * 1MB -or $digest -ne $digests[$size] -or -not $info.host -or
                    (($node -eq "local") -ne ($info.host -eq $localName))) {
                    throw "The $node copy failed its size, digest, or worker identity check."
                }
                $rows.Add([pscustomobject]@{ node=$node; job="copy-$size-mib"; sample=$sample; wall_ms=$timed.milliseconds; worker_ms=$info.job_ms; bytes_each_way=$returned.Length })
            }
            $outputDir = "results/$node-compute-$sample"
            $timed = Invoke-TimedJob "$node" @("--min-cpus", "1", "--min-ram-mib", "192", "--input", "prove_compute.py", "--output", "compute.json", "--out-dir", "$outputDir", "--", "python3", "prove_compute.py", "--ram-mib", "128")
            $info = Get-Content -Raw -LiteralPath "$outputDir/compute.json" | ConvertFrom-Json
            $expected = @("48ee32349dfe7c16d2bbaa674531c00a9bb16d6903b1a727415c86c1b695fcee", "f662b4d717a7ed458e8ca231b51f399abd7952725be5459aaacbce90d0f0608e")
            if ($info.cpu_processes -ne 2 -or $info.touched_mib -ne 128 -or $info.rss_kib -lt 131072 -or
                ($info.digests -join ",") -ne ($expected -join ",")) {
                throw "The $node compute job failed verification."
            }
            $rows.Add([pscustomobject]@{ node=$node; job="cpu-128-mib"; sample=$sample; wall_ms=$timed.milliseconds; worker_ms=$info.elapsed_ms; bytes_each_way=0 })
        }
        Write-Host "Verified sample $sample of $Samples on both workers."
    }
} finally {
    Pop-Location
    if ($container -match '^[a-f0-9]{64}$') { docker stop --time 2 "$container" | Out-Null }
    if ($rows.Count -gt 0) { $rows | Export-Csv -LiteralPath "$runDir/samples.csv" -NoTypeInformation -Encoding UTF8 }
}
"Recorded $($rows.Count) verified jobs in $runDir/samples.csv"
