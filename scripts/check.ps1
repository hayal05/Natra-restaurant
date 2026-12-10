# Local verification gate. Replaces CI while the project is not on GitHub.
# Run from the project root in PowerShell:   .\scripts\check.ps1
#   -Build   also runs `npm run build` (full installer build; slow, do it at the end of each phase)
# Full output goes to check-output.txt (git-ignored). On failure, paste only the last ~30 lines of it.
param([switch]$Build)

$ErrorActionPreference = "Continue"
$log = Join-Path (Get-Location) "check-output.txt"
"Natra check $(Get-Date -Format s)" | Out-File $log -Encoding utf8
$failed = @()

function Run-Step([string]$name, [scriptblock]$block) {
    Write-Host "== $name" -ForegroundColor Cyan
    "`n== $name" | Out-File $log -Append -Encoding utf8
    $out = & $block 2>&1 | Out-String
    $code = $LASTEXITCODE
    $out | Out-File $log -Append -Encoding utf8
    if ($code -ne 0) { Write-Host "   FAILED (exit $code)" -ForegroundColor Red; $script:failed += $name }
    else { Write-Host "   ok" -ForegroundColor Green }
    return $out
}

# 1. Frontend: every JS file must parse (needs Node)
Run-Step "JS syntax (node --check)" {
    $bad = 0
    Get-ChildItem src/js -Recurse -Filter *.js | ForEach-Object {
        node --check $_.FullName
        if ($LASTEXITCODE -ne 0) { $bad++ }
    }
    # Make the step's exit code reflect any failure (cmd /c exit sets $LASTEXITCODE)
    cmd /c "exit $bad"
} | Out-Null

# 1b. Money helpers (integer minor units) - plain Node, no dependencies
Run-Step "JS money tests (scripts/test_currency.mjs)" { node scripts/test_currency.mjs } | Out-Null
Run-Step "JS password tests (scripts/test_password.mjs)" { node scripts/test_password.mjs } | Out-Null
Run-Step "JS session tests (scripts/test_session.mjs)" { node scripts/test_session.mjs } | Out-Null
Run-Step "JS license error tests (scripts/test_license_errors.mjs)" { node scripts/test_license_errors.mjs } | Out-Null
Run-Step "JS key file tests (scripts/test_key_file.mjs)" { node scripts/test_key_file.mjs } | Out-Null
Run-Step "JS license request tests (scripts/test_license_request.mjs)" { node scripts/test_license_request.mjs } | Out-Null
Run-Step "JS license online tests (scripts/test_license_online.mjs)" { node scripts/test_license_online.mjs } | Out-Null
Run-Step "JS approval poll tests (scripts/test_approval_poll.mjs)" { node scripts/test_approval_poll.mjs } | Out-Null
Run-Step "JS html escape tests (scripts/test_html.mjs)" { node scripts/test_html.mjs } | Out-Null
Run-Step "JS innerHTML audit rule tests (scripts/test_audit_innerhtml.mjs)" { node scripts/test_audit_innerhtml.mjs } | Out-Null
Run-Step "JS innerHTML audit of src/ (scripts/audit_innerhtml.mjs, fails on any UNSAFE site)" { node scripts/audit_innerhtml.mjs } | Out-Null
Run-Step "CSP check (scripts/check_csp.mjs, fails if the strict CSP is off or src/ breaks it)" { node scripts/check_csp.mjs } | Out-Null
Run-Step "Secrets check (scripts/check_secrets.mjs, fails if a secret could reach SQLite, logs, the screen or an export)" { node scripts/check_secrets.mjs } | Out-Null
Run-Step "Cloud backup script guard (scripts/check_backup_script.mjs, no password, TLS verify-full, verified dump, two locations)" { node scripts/check_backup_script.mjs } | Out-Null
Run-Step "Update path guard (scripts/check_update_path.mjs, one version, stable identifier, data outside the program folder, newer-data guard)" { node scripts/check_update_path.mjs } | Out-Null
Run-Step "Panic policy guard (scripts/check_panic_policy.mjs, release unwinds, background loops supervised)" { node scripts/check_panic_policy.mjs } | Out-Null
Run-Step "JS CA file tests (scripts/test_ca_file.mjs)" { node scripts/test_ca_file.mjs } | Out-Null
Run-Step "JS sync form tests (scripts/test_sync_form.mjs)" { node scripts/test_sync_form.mjs } | Out-Null
Run-Step "JS sync status tests (scripts/test_sync_status.mjs)" { node scripts/test_sync_status.mjs } | Out-Null

# 2. Dependencies from the lockfile (only once package-lock.json exists)
if (Test-Path package-lock.json) { Run-Step "npm ci" { npm ci --no-audit --no-fund } | Out-Null }
else { Write-Host '== npm ci skipped: package-lock.json missing (run "npm install" once and keep the file)' -ForegroundColor Yellow }

# 3. Rust tests
Push-Location src-tauri
$testOut = Run-Step "cargo test" { cargo test 2>&1 }
$passed = ([regex]::Matches($testOut, "(\d+) passed") | ForEach-Object { [int]$_.Groups[1].Value } | Measure-Object -Sum).Sum
Write-Host "   tests passed: $passed"
"tests passed: $passed" | Out-File $log -Append -Encoding utf8

# 4. Clippy (warnings are reported, not fatal, until the baseline is cleaned up)
Run-Step "cargo clippy --all-targets" { cargo clippy --all-targets 2>&1 } | Out-Null
Pop-Location

# 5. Optional full build
if ($Build) { Run-Step "npm run build" { npm run build } | Out-Null }

if ($failed.Count -gt 0) {
    Write-Host "`nFAILED: $($failed -join ', ')" -ForegroundColor Red
    Write-Host "Paste only the last ~30 lines:  Get-Content check-output.txt -Tail 30"
    exit 1
}
Write-Host "`nAll checks passed. Tests passed: $passed" -ForegroundColor Green
