$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

Write-Host "Kuldur requires Rust, Ollama, and these local models:"
Write-Host "  huihui_ai/qwen3-coder-abliterated:30b"
Write-Host "  nomic-embed-text"
Write-Host "Model downloads are intentionally manual: ollama pull <model>."

Push-Location $root
try {
    & rustc --version
    & cargo --version
    & ollama --version
    & cargo test
    & cargo build --release
}
finally {
    Pop-Location
}
