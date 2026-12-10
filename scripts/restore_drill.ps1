# P5-13: RESTORE DRILL. Restores a dump made by scripts/backup_cloud.ps1 into a SCRATCH database and checks that the
# totals match the dump's manifest. Proves the backup can actually be restored, before the day you need it.
# Guide: docs/CLOUD_BACKUP.md.   Written, not run in chat (Rule 1).
#
#   .\scripts\restore_drill.ps1 -Folder <backup folder> -ScratchDb natra_drill -Recreate
#   .\scripts\restore_drill.ps1 -DumpFile <natra-....dump> -ScratchDb natra_drill -Recreate
#
# SAFETY: it only ever writes to the database named by -ScratchDb, whose name must contain scratch, drill, restore or
# test, and it refuses the live database (NATRA_PG_HOST / NATRA_PG_PORT / NATRA_PG_DB) outright. The scratch server is
# local by default (docker, a local PostgreSQL). No password in this script: use pgpass.conf (see the guide).
# Exit codes: 0 totals match | 1 setup or safety refusal | 2 restore failed | 3 totals or version differ.
param(
    [string]$DumpFile,
    [string]$Folder    = $env:NATRA_BACKUP_PRIMARY,      # newest natra-*.dump in it is used when -DumpFile is not given
    [string]$ScratchHost = "localhost",
    [int]   $ScratchPort = 5432,
    [Parameter(Mandatory = $true)][string]$ScratchDb,
    [string]$ScratchUser = "postgres",                    # needs CREATEDB for -Recreate, and rights to restore
    [string]$CaFile    = $env:NATRA_PG_CA,                # only for a NON-local scratch server (TLS verify-full)
    [string]$PgBin     = $env:NATRA_PG_BIN,
    [switch]$Recreate                                     # drop and create the scratch database first
)

$ErrorActionPreference = "Stop"
$script:Log = $null
function Write-Log([string]$msg, [string]$level = "INFO") {
    $line = "{0} [{1}] {2}" -f (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ"), $level, $msg
    if ($level -eq "ERROR") { Write-Host $line -ForegroundColor Red } elseif ($level -eq "WARN") { Write-Host $line -ForegroundColor Yellow } else { Write-Host $line }
    if ($script:Log) { try { Add-Content -LiteralPath $script:Log -Value $line -Encoding UTF8 } catch { } }
}
function Stop-With([int]$code, [string]$msg) { Write-Log $msg "ERROR"; exit $code }
function Quote-Arg([string]$s) { '"' + ($s -replace '"', '\"') + '"' }
function Invoke-Native([string]$exe, [string[]]$arguments, [hashtable]$extraEnv = @{}) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exe
    $psi.Arguments = ($arguments | ForEach-Object { Quote-Arg $_ }) -join " "
    $psi.UseShellExecute = $false; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.CreateNoWindow = $true
    foreach ($k in $extraEnv.Keys) { $psi.EnvironmentVariables[$k] = [string]$extraEnv[$k] }
    $p = [System.Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    $p.WaitForExit()
    return [pscustomobject]@{ Code = $p.ExitCode; Out = $o.Result; Err = $e.Result }
}
function Find-Tool([string]$name) {
    if ($PgBin) { $p = Join-Path $PgBin ($name + ".exe"); if (Test-Path -LiteralPath $p) { return $p }; Stop-With 1 "$name.exe not found in -PgBin '$PgBin'." }
    $cmd = Get-Command $name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $found = Get-ChildItem "C:\Program Files\PostgreSQL\*\bin\$name.exe" -ErrorAction SilentlyContinue |
        Sort-Object { [int](($_.FullName -split '\\')[3]) } -Descending | Select-Object -First 1
    if ($found) { return $found.FullName }
    Stop-With 1 "$name.exe not found. Install the PostgreSQL client tools or pass -PgBin."
}

# ---------------------------------------------------------------- safety first
if ($ScratchDb -notmatch '^[A-Za-z0-9_]+$') { Stop-With 1 "-ScratchDb may only contain letters, digits and underscores." }
if ($ScratchDb -notmatch '(?i)(scratch|drill|restore|test)') { Stop-With 1 "-ScratchDb '$ScratchDb' does not look like a scratch database (its name must contain scratch, drill, restore or test)." }
$liveHost = $env:NATRA_PG_HOST; $liveDb = $env:NATRA_PG_DB
$livePort = if ($env:NATRA_PG_PORT) { [int]$env:NATRA_PG_PORT } else { 5432 }
if ($liveHost -and $liveDb -and ($ScratchHost -ieq $liveHost) -and ($ScratchPort -eq $livePort) -and ($ScratchDb -ieq $liveDb)) {
    Stop-With 1 "That is the LIVE database. The drill never touches it."
}
$isLocal = @("localhost", "127.0.0.1", "::1") -contains $ScratchHost.ToLower()
if (-not $isLocal -and (-not $CaFile -or -not (Test-Path -LiteralPath $CaFile))) { Stop-With 1 "A scratch server that is not local needs -CaFile (TLS verify-full)." }
if ($isLocal) { $env2 = @{ PGSSLMODE = "prefer"; PGCONNECT_TIMEOUT = "20"; PGAPPNAME = "natra-drill" } }
else          { $env2 = @{ PGSSLMODE = "verify-full"; PGSSLROOTCERT = $CaFile; PGCONNECT_TIMEOUT = "20"; PGAPPNAME = "natra-drill" } }
$hasPassFile = Test-Path -LiteralPath (Join-Path $env:APPDATA "postgresql\pgpass.conf")
if (-not $hasPassFile -and -not $env:PGPASSFILE -and -not $env:PGPASSWORD) {
    Stop-With 1 "No password source for $ScratchUser. Add a line for the scratch server to %APPDATA%\postgresql\pgpass.conf; do not put it in this script."
}

# ---------------------------------------------------------------- find the dump and prove it is intact
if (-not $DumpFile) {
    if (-not $Folder) { Stop-With 1 "Give -DumpFile or -Folder (or NATRA_BACKUP_PRIMARY)." }
    $newest = Get-ChildItem -LiteralPath $Folder -Filter "natra-*.dump" -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
    if (-not $newest) { Stop-With 1 "No natra-*.dump in '$Folder'." }
    $DumpFile = $newest.FullName
}
if (-not (Test-Path -LiteralPath $DumpFile)) { Stop-With 1 "Dump file '$DumpFile' not found." }
$script:Log = Join-Path (Split-Path -Parent (Resolve-Path -LiteralPath $DumpFile)) "restore-drill-log.txt"
$manifestPath = $DumpFile + ".json"
if (-not (Test-Path -LiteralPath $manifestPath)) { Stop-With 1 "The manifest '$manifestPath' is missing; the drill compares totals against it." }
$m = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
$sha = (Get-FileHash -LiteralPath $DumpFile -Algorithm SHA256).Hash.ToLower()
if ($sha -ne $m.sha256) { Stop-With 2 "The dump's SHA-256 does not match its manifest: the file is damaged or was changed. Use the copy in the other location." }
Write-Log ("Dump {0} ({1:N0} bytes) matches its manifest ({2})." -f (Split-Path -Leaf $DumpFile), (Get-Item -LiteralPath $DumpFile).Length, $m.created_utc)

$psql = Find-Tool "psql"; $pgRestore = Find-Tool "pg_restore"
$base = @("--host", $ScratchHost, "--port", "$ScratchPort", "--username", $ScratchUser)

# ---------------------------------------------------------------- prepare the scratch database
$maint = Invoke-Native $psql ($base + @("--dbname", "postgres", "--no-psqlrc", "--tuples-only", "--no-align", "--command", "SELECT 1")) $env2
if ($maint.Code -ne 0) { Stop-With 1 "Cannot connect to the scratch server ${ScratchHost}:$ScratchPort : $($maint.Err.Trim())" }
if ($Recreate) {
    Write-Log "Recreating scratch database $ScratchDb ..."
    $r = Invoke-Native $psql ($base + @("--dbname", "postgres", "--no-psqlrc", "--command", "DROP DATABASE IF EXISTS `"$ScratchDb`" WITH (FORCE)")) $env2
    if ($r.Code -ne 0) { Stop-With 1 "Could not drop the scratch database: $($r.Err.Trim())" }
    $r = Invoke-Native $psql ($base + @("--dbname", "postgres", "--no-psqlrc", "--command", "CREATE DATABASE `"$ScratchDb`"")) $env2
    if ($r.Code -ne 0) { Stop-With 1 "Could not create the scratch database: $($r.Err.Trim())" }
} else {
    $has = Invoke-Native $psql ($base + @("--dbname", $ScratchDb, "--no-psqlrc", "--tuples-only", "--no-align", "--command", "SELECT count(*) FROM pg_tables WHERE schemaname IN ('public','licensing')")) $env2
    if ($has.Code -ne 0) { Stop-With 1 "Cannot open scratch database ${ScratchDb}: $($has.Err.Trim()) (create it, or use -Recreate)." }
    if ([int]$has.Out.Trim() -gt 0) { Stop-With 1 "Scratch database $ScratchDb already has tables. Use -Recreate to start clean." }
}

# ---------------------------------------------------------------- restore
Write-Log "Restoring into $ScratchDb ..."
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$rs = Invoke-Native $pgRestore ($base + @("--dbname", $ScratchDb, "--no-owner", "--no-acl", "--exit-on-error", $DumpFile)) $env2
$sw.Stop()
if ($rs.Code -ne 0) { Stop-With 2 "pg_restore failed (exit $($rs.Code)): $($rs.Err.Trim())" }
Write-Log ("Restore finished in {0:N1} s." -f $sw.Elapsed.TotalSeconds)

# ---------------------------------------------------------------- totals
$tables = @($m.rows_before.PSObject.Properties | ForEach-Object { $_.Name })
if ($tables.Count -eq 0) { Stop-With 1 "The manifest has no row counts." }
$sql = ($tables | ForEach-Object { "SELECT '$_' AS t, count(*) AS n FROM public.$_" }) -join " UNION ALL "
$c = Invoke-Native $psql ($base + @("--dbname", $ScratchDb, "--no-psqlrc", "--tuples-only", "--no-align", "--field-separator", "=", "--command", $sql)) $env2
if ($c.Code -ne 0) { Stop-With 2 "Counting the restored tables failed: $($c.Err.Trim())" }
$restored = @{}
foreach ($line in ($c.Out -split "`r?`n")) { if ($line -match '^([a-z_]+)=(\d+)$') { $restored[$Matches[1]] = [int64]$Matches[2] } }

$bad = @()
foreach ($t in $tables) {
    $lo = [int64]$m.rows_before.$t; $hi = [int64]$m.rows_after.$t; $n = $restored[$t]
    if ($n -eq $null -or $n -lt $lo -or $n -gt $hi) { $verdict = "DIFFERENT"; $bad += $t } else { $verdict = "ok" }
    Write-Log ("  {0,-34} restored {1,8}   dump saw {2}..{3}   {4}" -f $t, $n, $lo, $hi, $verdict)
}
$vq = Invoke-Native $psql ($base + @("--dbname", $ScratchDb, "--no-psqlrc", "--tuples-only", "--no-align", "--command", "SELECT max(version) FROM public.schema_version")) $env2
$ver = if ($vq.Code -eq 0 -and $vq.Out.Trim() -match '^\d+$') { [int]$vq.Out.Trim() } else { -1 }
if ($m.schema_version -and $ver -ne [int]$m.schema_version) { $bad += "schema_version"; Write-Log "  schema_version restored $ver, dump had $($m.schema_version)   DIFFERENT" "ERROR" }
else { Write-Log "  schema_version $ver" }

if ($bad.Count -gt 0) { Stop-With 3 "Totals differ for: $($bad -join ', '). Do NOT trust this backup until that is explained." }
Write-Log "RESTORE DRILL PASSED: every table matches the dump's manifest. Scratch database $ScratchDb is left in place for you to look at; drop it when done."
exit 0
