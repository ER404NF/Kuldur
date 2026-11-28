# Decisions (locked 2026-11-28)

1. **Two models**: fast abliterated 8B for research/learning + a 14B-class coder
   for heavy coding. Switchable per task.
2. **Research view**: step-by-step (each page opened + text read) via OpenCLI.
   Not a literal "watch the browser scroll" view.
3. **Build**: custom backend + custom UI (not wrapping an existing agent).
4. **No desktop control** — to spare the laptop and reduce risk.
5. **Sandboxed**: path allowlist + confirm-before-risky; web content untrusted.

## Hard constraint
8 GB VRAM. 8B runs fast on GPU; 14B spills to CPU (slower); 27B+ not viable
locally. "Self-improvement" = growing memory + skills, not changing weights.
