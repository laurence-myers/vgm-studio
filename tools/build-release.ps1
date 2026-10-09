# SPDX-License-Identifier: GPL-2.0-or-later
#
# Builds the release vgmstudio.exe and puts its console launcher beside it as
# vgmstudio.com, in target/release.
#
# vgmstudio.exe is GUI-subsystem (no console flash on double-click), and a shell
# does not wait for one. vgmstudio.com is the console-subsystem launcher that
# does wait; `vgmstudio` typed in cmd or PowerShell picks .com before .exe
# (PATHEXT order). Cargo cannot name a binary `.com`, hence this copy. Ship the
# two files together.
#
# No `$ErrorActionPreference = "Stop"`: Windows PowerShell 5.1 turns cargo's
# progress on stderr into a terminating error once output is redirected.

cargo build --release -p vgms-app --bin vgmstudio --bin vgmstudio-console
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$release = Join-Path $PSScriptRoot "../target/release"
Copy-Item (Join-Path $release "vgmstudio-console.exe") (Join-Path $release "vgmstudio.com") -Force -ErrorAction Stop
Write-Host "Built $release/vgmstudio.exe and $release/vgmstudio.com"
