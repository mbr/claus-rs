# Offline `stream-json` fixtures: `claude` `2.1.299`

The probe ran the CLI with a disposable home and working directory, a dummy key and a loopback-only mock Messages API. The mock scripted SSE responses, including tool calls, thinking and signatures. The CLI produced the stdout records. Persistent runs used bidirectional `stream-json`, partial messages, user replay and permission prompts over stdio.

Each `NAME.jsonl` is an ordered stdout excerpt, one object per line. `NAME.stdin.jsonl` contains host input where ordering matters. These are not byte-for-byte logs: we omitted records and fields, shortened lists, removed account data and command descriptions, and replaced paths with `.` or basenames. We stripped generated prose from compaction and tool results, using the short `tool_use_result` for the cancelled write. Temporary IDs and delta boundaries are original. No records were synthesized offline; `isSynthetic` and `<synthetic>` came from the CLI.

- `turns`: the host sent the same prompt again after the first command finished. Match replay and lifecycle by UUID. Complete blocks precede their stream stops.
- `controls`: after the `initialize` reply, the host pipelined all remaining requests. Replies arrived out of order.
- `allow`, `deny`, `nested`: concatenate the two `partial_json` strings for the outer call. The CLI echoed the host decision. The probe checked that only `allow` wrote `marker.txt`.
- `cancel`: the host sent `interrupt` after `can_use_tool`, then a late allow after reading `control_cancel_request`, before reading the interrupt reply. No echo or write. In `pending` the host closed stdin at the permission request.
- `interrupt`, `queued`: the mock held the stream open after a delta. In `queued` the next command was already queued when the host interrupted.
- `failure`: mock HTTP `400`, result subtype `success` with `is_error: true`, exit status `1`.
- `create`, `resume`: separate processes in the same directory with `--session-id` then `--resume`. Only the new prompt was replayed; the mock saw the previous answer in history.
