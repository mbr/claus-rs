# Native JSONL, `claude` `2.1.358` on Linux

These are sanitized excerpts from a fresh `--session-id` followed by `--resume` runs for parallel reads, `/compact`, a subagent and `/rename`. The CLI ran in an isolated filesystem and network namespace with a disposable home, `CLAUDE_CONFIG_DIR` override, empty settings sources, safe mode, a dummy key and a scripted loopback Messages server. The same probe on `2.1.299` produced the same project keys and basic layout without the `model-calls` log.

`native.jsonl` is the main file. The sibling UUID directory contained `custom-title.json`, `subagents/agent-*` and `subagents/model-calls/calls.jsonl.record`. The tests pair the recorded relative names with their contents in memory. We retained native IDs and order but omitted records, environment data, request payloads and other fields. Some parent links consequently point outside the excerpts. Generated text and tool output were shortened or replaced with `[omitted]`.
