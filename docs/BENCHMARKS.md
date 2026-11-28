# Benchmarks (M0, 2026-11-28)

Machine: RTX 4060 Laptop (8188 MiB VRAM; ~1.3 GB already used by Windows/apps
before loading anything), Ryzen 7 7435HS, 16 GB RAM. Ollama 0.40.19.
Prompt: ~200-word explanation, 300 tokens max. Thinking disabled. Raw data in
`scripts/m0_results.json`; reproduce with `python scripts/m0_bench.py`.

## Throughput by context size
| Model | ctx | tok/s | Placement | Notes |
|-------|-----|-------|-----------|-------|
| agent `huihui_ai/qwen3-abliterated:8b` (5.0 GB) | 4096 | 33.9* | 100% GPU | *first run, includes warmup |
| | **8192** | **48.4** | **100% GPU** | sweet spot |
| | 16384 | 19.7 | 17% CPU / 83% GPU | KV cache spills, 2.5x slower |
| coder `qwen2.5-coder:14b` (9.0 GB) | 4096 | 5.5 | 38% CPU / 62% GPU | |
| | 8192 | 5.2 | 41% CPU / 59% GPU | |
| | 16384 | 4.4 | 49% CPU / 51% GPU | |

Cold load: 41-66 s the first time (reading from disk), 6-16 s afterwards.
Switching models means unloading one and loading the other, so expect that delay.

## Tool-calling (5 attempts each, "list the files using the tool")
| Model | Structured `tool_calls` | Notes |
|-------|------------------------|-------|
| agent 8B | **5/5** | works natively |
| coder 14B | **0/5** | emits the correct call as JSON *text* in `content`: `{"name": "run_command", "arguments": {"command": "ls"}}` |

The coder's calls are right, just in the wrong field. The M1 loop will parse
that JSON from `content` as a fallback (and the coder will only be used for
code-writing steps anyway).

## Decisions
- **Agent: 8B at num_ctx 8192.** Fully on GPU at ~48 tok/s. Do not go to 16k
  without a smaller KV cache (e.g. flash attention + q8 KV cache; test in M6).
- **Coder: 14B at num_ctx 4096**, used sparingly. ~5 tok/s is usable for a
  focused code task, not for long agent loops. Roughly 40% runs on CPU.
- **Open question:** `qwen2.5-coder:7b` (~4.7 GB) would fit fully on GPU and
  likely run ~40+ tok/s, at some cost in code quality. Worth A/B testing in M1.

## Coding comparison (6 tasks, hidden asserts; `scripts/m0_codecompare.py`)
One sample per task at temperature 0.2, so treat differences of 1 task as noise.
Tests were validated with a reference solution; failures are real model bugs.

| Model | Passed | Total time | Notes |
|-------|--------|-----------|-------|
| **coder 30B abliterated (MoE)** | **6/6** | 360 s (196 s of it was cold load) | passed every task, incl. the two all others failed |
| coder 14B (partly CPU) | 4/6 | 252 s | failed expr_eval, wordwrap |
| agent 8B, thinking off | 3/6 | 45 s | failed expr_eval, toposort, wordwrap |
| coder 7B | 2/6 | 39 s | failed expr_eval, dijkstra, toposort, wordwrap |
| agent 8B, thinking on | 1/6 | 431 s | 2 runs hit the 4000-token cap with no answer |

Findings:
- Every model failed `expr_eval` (parser with precedence + unary minus) and
  `wordwrap` (e.g. an over-long first word produced an empty line).
- Thinking mode did not help on code: slower (10x) and worse here.
- The 8B with thinking off matches the 7B coder on quality at the same speed,
  so a 7B coder adds little over the agent model. Only the 14B is clearly better.
- Neither Qwen2.5-Coder model is abliterated. Official `qwen3-coder:30b` is not
  either; an abliterated build exists: `huihui_ai/qwen3-coder-abliterated:30b`.

## 30B abliterated coder (`huihui_ai/qwen3-coder-abliterated:30b`, 18-19 GB, MoE ~3B active)
| ctx | gen tok/s | placement | cold load | free RAM while loaded |
|-----|-----------|-----------|-----------|----------------------|
| 4096 | 8.8 | 67% CPU / 33% GPU | 178 s | 5.5 -> 0.1 GB |
| 8192 | 7.0 | 68% CPU / 32% GPU | 113 s | 8.5 -> 0.5 GB |

Tool-calling 5/5 (native). Coding 6/6. It is abliterated, unlike the Qwen2.5 coders.
Caveats: single sample per task; RAM is at the limit (expect paging, close other
apps); every swap from the 8B costs a 2-3 minute load.

## Updated decision
- **Coder: `huihui_ai/qwen3-coder-abliterated:30b`, num_ctx 4096**, for hard
  coding steps only. ~9 tok/s is about 1.7x the 14B and it is clearly better.
- **Agent stays the 8B** (48 tok/s) for orchestration, research and light coding.
- The 14B and 7B coders are superseded and can be removed to save ~14 GB.

## Decision revision (user): single model
The 8B, 14B and 7B were deleted from Ollama. **`huihui_ai/qwen3-coder-abliterated:30b` is now both agent and coder**
(only `nomic-embed-text` is kept, for M4). Consequences: ~9 tok/s for everything
(vs 48 tok/s on the 8B), no model-swap delay, and ~0.1 GB free RAM while loaded.
The 8B can be re-pulled any time: `ollama pull huihui_ai/qwen3-abliterated:8b`.
