# Builds the Blink.exe that goes on the download page, into dist\.
# The normal build leaves the folder names of the PC it was built on inside the file; this one doesn't.
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$out = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$PSScriptRoot\target" }
# These replace the flags in .cargo\config.toml, so the static C runtime is repeated here.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$cargo=cargo", "--remap-path-prefix=$PSScriptRoot=blink"
) -join [char]0x1f
# The same for the C code of the sound library.
$env:CFLAGS = "/d1trimfile:$cargo\"
cargo build --release --locked --manifest-path "$PSScriptRoot\Cargo.toml"
if ($LASTEXITCODE) { exit 1 }
New-Item -ItemType Directory -Force "$PSScriptRoot\dist" | Out-Null
Copy-Item "$out\release\blink.exe" "$PSScriptRoot\dist\Blink-release.exe" -Force
(Get-FileHash "$PSScriptRoot\dist\Blink-release.exe").Hash
