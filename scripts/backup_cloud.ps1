# P5-12: scheduled pg_dump of the NATRA cloud database to TWO locations (Raff keeps only 3 days).
# Runs on the OWNER's Windows PC (or any Windows machine you control), never inside the app.
# Full guide: docs/CLOUD_BACKUP.md.   Written, not run in chat (Rule 1).
#
#   .\scripts\backup_cloud.ps1 -Check              tools + connection + folders, makes no dump
#   .\scripts\backup_cloud.ps1                      one backup now
#   .\scripts\backup_cloud.ps1 -Register            create the daily Windows scheduled task
#
# Secrets: this script has NO password. The `natra_backup` password comes from the standard
# PostgreSQL password file (%APPDATA%\postgresql\pgpass.conf) or, for a one-off, from the
# PGPASSWORD variable of your own session. Never type it on a command line or commit it.
# Exit codes: 0 ok | 1 setup/config | 2 dump or verification failed | 3 second copy failed.
param(
    [string]$DbHost   = $env:NATRA_PG_HOST,
    [int]   $Port     = $(if ($env:NATRA_PG_PORT) { [int]$env:NATRA_PG_PORT } else { 5432 }),
    [string]$Database = $env:NATRA_PG_DB,
    [string]$User     = $(if ($env:NATRA_PG_USER) { $env:NATRA_PG_USER } else { "natra_backup" }),
    [string]$CaFile   = $env:NATRA_PG_CA,          # the Raff CA certificate (same file the app uses)
    [string]$Primary  = $(if ($env:NATRA_BACKUP_PRIMARY) { $env:NATRA_BACKUP_PRIMARY } else { Join-Path $env:USERPROFILE "NatraCloudBackups" }),
    [string]$Second   = $env:NATRA_BACKUP_SECOND,  # ANOTHER drive, a network share or a cloud-synced folder
    [int]   $KeepDays = 30,
    [int]   $KeepMin  = 7,
    [string]$PgBin    = $env:NATRA_PG_BIN,         # folder holding pg_dump.exe, if it is not in PATH
    [string]$At       = "02:30",                   # -Register only
    [switch]$Check,
    [switch]$Register
)

$ErrorActionPreference = "Stop"
$script:Log = $null

function Write-Log([string]$msg, [string]$level = "INFO") {
    $line = "{0} [{1}] {2}" -f (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ"), $level, $msg
    if ($level -eq "ERROR") { Write-Host $line -ForegroundColor Red }
    elseif ($level -eq "WARN") { Write-Host $line -ForegroundColor Yellow }
    else { Write-Host $line }
    if ($script:Log) { try { Add-Content -LiteralPath $script:Log -Value $line -Encoding UTF8 } catch { } }
}
function Stop-With([int]$code, [string]$msg) { Write-Log $msg "ERROR"; exit $code }

function Quote-Arg([string]$s) { '"' + ($s -replace '"', '\"') + '"' }

# Runs a program and captures output without PowerShell turning stderr text into errors (PS 5.1 safe).
function Invoke-Native([string]$exe, [string[]]$arguments, [hashtable]$extraEnv = @{}) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exe
    $psi.Arguments = ($arguments | ForEach-Object { Quote-Arg $_ }) -join " "
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    foreach ($k in $extraEnv.Keys) { $psi.EnvironmentVariables[$k] = [string]$extraEnv[$k] }
    $p = [System.Diagnostics.Process]::Start($psi)
    $outTask = $p.StandardOutput.ReadToEndAsync()
    $errTask = $p.StandardError.ReadToEndAsync()
    $p.WaitForExit()
    return [pscustomobject]@{ Code = $p.ExitCode; Out = $outTask.Result; Err = $errTask.Result }
}

function Find-Tool([string]$name) {
    if ($PgBin) {
        $p = Join-Path $PgBin ($name + ".exe")
        if (Test-Path -LiteralPath $p) { return $p }
        Stop-With 1 "$name.exe not found in -PgBin '$PgBin'."
    }
    $cmd = Get-Command $name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $found = Get-ChildItem "C:\Program Files\PostgreSQL\*\bin\$name.exe" -ErrorAction SilentlyContinue |
        Sort-Object { [int](($_.FullName -split '\\')[3]) } -Descending | Select-Object -First 1
    if ($found) { return $found.FullName }
    Stop-With 1 "$name.exe not found. Install the PostgreSQL client tools (same major version as the server or newer) or pass -PgBin."
}

# ---------------------------------------------------------------- -Register
if ($Register) {
    if (-not $Second) { Stop-With 1 "-Register needs -Second (the second location)." }
    foreach ($pair in @(@("DbHost", $DbHost), @("Database", $Database), @("CaFile", $CaFile))) {
        if (-not $pair[1]) { Stop-With 1 "-Register needs -$($pair[0])." }
    }
    $taskArgs = "-NoProfile -ExecutionPolicy Bypass -File {0} -DbHost {1} -Port {2} -Database {3} -User {4} -CaFile {5} -Primary {6} -Second {7} -KeepDays {8} -KeepMin {9}" -f `
        (Quote-Arg $PSCommandPath), (Quote-Arg $DbHost), $Port, (Quote-Arg $Database), (Quote-Arg $User), (Quote-Arg $CaFile), `
        (Quote-Arg $Primary), (Quote-Arg $Second), $KeepDays, $KeepMin
    if ($PgBin) { $taskArgs += " -PgBin " + (Quote-Arg $PgBin) }
    $action   = New-ScheduledTaskAction -Execute "powershell.exe" -Argument $taskArgs
    $trigger  = New-ScheduledTaskTrigger -Daily -At $At
    # StartWhenAvailable: a PC that was off at the planned time runs the backup as soon as it is on.
    $settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Hours 2) -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName "Natra cloud backup" -Action $action -Trigger $trigger -Settings $settings `
        -Description "NATRA pg_dump to two locations (docs/CLOUD_BACKUP.md)" -Force | Out-Null
    Write-Host "Task 'Natra cloud backup' registered: daily at $At as $env:USERNAME (the password file must be in this user's profile)."
    Write-Host "Test it now:  Start-ScheduledTask -TaskName 'Natra cloud backup'   then read $Primary\backup-log.txt"
    exit 0
}

# ---------------------------------------------------------------- setup checks
if (-not $DbHost)   { Stop-With 1 "Missing database host (-DbHost or NATRA_PG_HOST)." }
if (-not $Database) { Stop-With 1 "Missing database name (-Database or NATRA_PG_DB)." }
if (-not $CaFile -or -not (Test-Path -LiteralPath $CaFile)) { Stop-With 1 "Missing or unreadable CA certificate (-CaFile or NATRA_PG_CA). TLS is never switched off." }
if ($User -eq "natra_app") { Stop-With 1 "natra_app cannot read tables; use the read-only backup role natra_backup (postgres/ops/backup_role.sql)." }
if (-not $Second) { Stop-With 1 "Missing second location (-Second or NATRA_BACKUP_SECOND). One copy on one machine is not a backup plan." }
if ((Resolve-Path -LiteralPath $Primary -ErrorAction SilentlyContinue) -and
    ([System.IO.Path]::GetFullPath($Primary).TrimEnd('\') -ieq [System.IO.Path]::GetFullPath($Second).TrimEnd('\'))) {
    Stop-With 1 "-Primary and -Second are the same folder."
}
foreach ($d in @($Primary, $Second)) {
    try { New-Item -ItemType Directory -Force -Path $d | Out-Null } catch { Stop-With 1 "Cannot create or reach folder '$d': $($_.Exception.Message)" }
}
$script:Log = Join-Path $Primary "backup-log.txt"
if ((Test-Path -LiteralPath $script:Log) -and ((Get-Item -LiteralPath $script:Log).Length -gt 1MB)) {
    Move-Item -LiteralPath $script:Log -Destination ($script:Log + ".old") -Force
}
$hasPassFile = Test-Path -LiteralPath (Join-Path $env:APPDATA "postgresql\pgpass.conf")
if (-not $hasPassFile -and -not $env:PGPASSFILE -and -not $env:PGPASSWORD) {
    Stop-With 1 "No password source for $User. Create %APPDATA%\postgresql\pgpass.conf (see docs/CLOUD_BACKUP.md); do not put the password in this script."
}

$pgDump = Find-Tool "pg_dump"; $pgRestore = Find-Tool "pg_restore"; $psql = Find-Tool "psql"
$conn = @("--host", $DbHost, "--port", "$Port", "--username", $User, "--dbname", $Database)
$env2 = @{ PGSSLMODE = "verify-full"; PGSSLROOTCERT = $CaFile; PGCONNECT_TIMEOUT = "20"; PGAPPNAME = "natra-backup" }

# The tables whose row counts go into the manifest (restore drill P5-13 compares against them).
# Rows are never hard-deleted (docs/HARD_DELETES.md), so a count only grows: the restored count must lie
# between "before" and "after" (change_log can shrink by compaction, so it is not in this list).
$countTables = @("restaurants","devices","users","settings","waiters","categories","items","raw_materials",
                 "raw_material_purchases","expenses","sales","sale_items","raw_material_month_closings",
                 "raw_material_month_closing_lines","raw_material_closing_audit")
function Get-Counts {
    $sql = ($countTables | ForEach-Object { "SELECT '$_' AS t, count(*) AS n FROM public.$_" }) -join " UNION ALL "
    $r = Invoke-Native $psql ($conn + @("--no-psqlrc", "--tuples-only", "--no-align", "--field-separator", "=", "--command", $sql)) $env2
    if ($r.Code -ne 0) { Stop-With 2 "Row count query failed: $($r.Err.Trim())" }
    $h = [ordered]@{}
    foreach ($line in ($r.Out -split "`r?`n")) { if ($line -match '^([a-z_]+)=(\d+)$') { $h[$Matches[1]] = [int64]$Matches[2] } }
    if ($h.Count -ne $countTables.Count) { Stop-With 2 "Row count query returned $($h.Count) of $($countTables.Count) tables." }
    return $h
}

function Get-SchemaVersion {
    $r = Invoke-Native $psql ($conn + @("--no-psqlrc", "--tuples-only", "--no-align", "--command", "SELECT max(version) FROM public.schema_version")) $env2
    if ($r.Code -ne 0 -or $r.Out.Trim() -notmatch '^\d+$') { Stop-With 2 "Schema version query failed: $($r.Err.Trim())" }
    return [int]$r.Out.Trim()
}

# server vs client version: pg_dump must be at least as new as the server
$ver = Invoke-Native $psql ($conn + @("--no-psqlrc", "--tuples-only", "--no-align", "--command", "SHOW server_version_num")) $env2
if ($ver.Code -ne 0) { Stop-With 1 "Cannot connect to the cloud database: $($ver.Err.Trim())" }
$serverNum = [int]($ver.Out.Trim())
$dumpVer = (Invoke-Native $pgDump @("--version")).Out.Trim()
if ($dumpVer -match '(\d+)(?:\.\d+)?') { $clientMajor = [int]$Matches[1] } else { Stop-With 1 "Cannot read the pg_dump version: $dumpVer" }
$serverMajor = [math]::Floor($serverNum / 10000)
if ($clientMajor -lt $serverMajor) { Stop-With 1 "pg_dump is version $clientMajor but the server is $serverMajor; install newer client tools (-PgBin)." }
Write-Log "Connected as $User to ${DbHost}:$Port/$Database (server $serverMajor, $dumpVer), TLS verify-full."

if ($Check) {
    $null = Get-Counts
    foreach ($d in @($Primary, $Second)) {
        $probe = Join-Path $d (".write-test-" + [guid]::NewGuid().ToString("N"))
        try { Set-Content -LiteralPath $probe -Value "ok"; Remove-Item -LiteralPath $probe -Force }
        catch { Stop-With 1 "Folder '$d' is not writable: $($_.Exception.Message)" }
        $drive = (Get-Item -LiteralPath $d).PSDrive
        if ($drive -and $drive.Free -ne $null) { Write-Log ("Folder {0}: {1:N0} MB free." -f $d, ($drive.Free / 1MB)) }
    }
    Write-Log "Check passed: tools, connection, read access and both folders are fine. No dump was made."
    exit 0
}

# ---------------------------------------------------------------- the dump
$stamp = (Get-Date).ToUniversalTime().ToString("yyyyMMdd-HHmmss") + "Z"
$name  = "natra-$stamp.dump"
$part  = Join-Path $Primary ($name + ".partial")    # a half-written file never looks like a backup
$final = Join-Path $Primary $name

$before = Get-Counts
$schemaVersion = Get-SchemaVersion
Write-Log "Dumping to $final ..."
$d = Invoke-Native $pgDump ($conn + @("--format=custom", "--compress=6", "--no-owner", "--no-acl", "--file", $part)) $env2
if ($d.Code -ne 0) {
    Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
    Stop-With 2 "pg_dump failed (exit $($d.Code)): $($d.Err.Trim())"
}
$after = Get-Counts

# verify: file exists and is not empty, pg_restore can read its table of contents, every table is in it
if (-not (Test-Path -LiteralPath $part) -or (Get-Item -LiteralPath $part).Length -le 0) { Stop-With 2 "The dump file is missing or empty." }
$toc = Invoke-Native $pgRestore @("--list", $part)
if ($toc.Code -ne 0) { Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue; Stop-With 2 "pg_restore cannot read the dump: $($toc.Err.Trim())" }
$missing = @()
foreach ($t in ($countTables + @("change_log"))) { if ($toc.Out -notmatch "TABLE DATA public $t(\s|$)") { $missing += $t } }
if ($missing.Count -gt 0) { Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue; Stop-With 2 "The dump has no data section for: $($missing -join ', ')." }

Move-Item -LiteralPath $part -Destination $final -Force
$size = (Get-Item -LiteralPath $final).Length
$sha  = (Get-FileHash -LiteralPath $final -Algorithm SHA256).Hash.ToLower()
$manifest = [ordered]@{
    file = $name; created_utc = (Get-Date).ToUniversalTime().ToString("s") + "Z"; bytes = $size; sha256 = $sha
    schema_version = $schemaVersion; server_major = $serverMajor; pg_dump = $dumpVer; database = $Database
    rows_before = $before; rows_after = $after
}
$manifestPath = $final + ".json"
($manifest | ConvertTo-Json -Depth 4) | Set-Content -LiteralPath $manifestPath -Encoding UTF8
Write-Log ("Dump verified: {0:N0} bytes, sha256 {1}. Sales rows {2}." -f $size, $sha, $after["sales"])

# ---------------------------------------------------------------- second location
$secondOk = $true
try {
    $sPart  = Join-Path $Second ($name + ".partial")
    $sFinal = Join-Path $Second $name
    Copy-Item -LiteralPath $final -Destination $sPart -Force
    $sSha = (Get-FileHash -LiteralPath $sPart -Algorithm SHA256).Hash.ToLower()
    if ($sSha -ne $sha) { Remove-Item -LiteralPath $sPart -Force -ErrorAction SilentlyContinue; throw "checksum differs after the copy" }
    Move-Item -LiteralPath $sPart -Destination $sFinal -Force
    Copy-Item -LiteralPath $manifestPath -Destination ($sFinal + ".json") -Force
    Write-Log "Second copy verified: $sFinal"
} catch {
    $secondOk = $false
    Write-Log "Second location FAILED ($Second): $($_.Exception.Message). The first copy is safe, but the backup is NOT redundant." "ERROR"
}

# ---------------------------------------------------------------- retention (only our own file pattern)
foreach ($dir in @($Primary, $Second)) {
    try {
        $all = @(Get-ChildItem -LiteralPath $dir -Filter "natra-*.dump" -File | Sort-Object LastWriteTimeUtc -Descending)
        $cut = (Get-Date).ToUniversalTime().AddDays(-$KeepDays)
        for ($i = $KeepMin; $i -lt $all.Count; $i++) {
            if ($all[$i].LastWriteTimeUtc -lt $cut) {
                Remove-Item -LiteralPath ($all[$i].FullName + ".json") -Force -ErrorAction SilentlyContinue
                Remove-Item -LiteralPath $all[$i].FullName -Force
                Write-Log "Removed old backup $($all[$i].Name) from $dir"
            }
        }
        Get-ChildItem -LiteralPath $dir -Filter "natra-*.dump.partial" -File |
            Where-Object { $_.LastWriteTimeUtc -lt (Get-Date).ToUniversalTime().AddDays(-1) } |
            Remove-Item -Force -ErrorAction SilentlyContinue
    } catch { Write-Log "Retention in '$dir' skipped: $($_.Exception.Message)" "WARN" }
}

if (-not $secondOk) { exit 3 }
Write-Log "Backup finished: both locations hold $name."
exit 0
