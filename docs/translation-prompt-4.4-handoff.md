# Translation utility handoff for Prompt 4.4

The Rust supervisor launches a utility on the first queued text block, with at
most one block in flight and a 32-request queue. Visible blocks run ahead of
offscreen blocks, with FIFO order within each priority. Reprioritization affects
queued blocks. The utility keeps one language direction resident until exit.
The browser process holds no translation model weights.

For startup and inference, a request with no reply for 17 seconds times out.
When the queue becomes empty, the supervisor closes the utility's stdin after
15 idle seconds. If the process is still live at 17 seconds, the supervisor
force-terminates it and waits for the OS to report exit. Dropping the supervisor
terminates and waits for its child. The caller can poll replies and observe
`ExitReport` without owning an OS process handle.

## Binary protocol version 1

| Byte range | Value |
| --- | --- |
| 0–1 | ASCII `PT` |
| 2 | Version `1` |
| 3 | Ready `1`, Translate `2`, Result `3`, Error `4` |
| 4–7 | Little-endian unsigned payload byte count, capped at 8,192 |
| 8–15 | Little-endian unsigned request ID |

The payload is UTF-8 plain text. Ready has ID 0 and an empty payload, and is
sent only after model initialization and sandbox checks. Translate and its
single response share a nonzero request ID. Closing stdin requests graceful
shutdown. Stdout carries frames and stderr carries diagnostics. C++ inference
passes one text block to Bergamot per call. Bergamot can split that block into
sentences internally.

## Models and native build

Provision assets from a trusted registry snapshot, verify compressed and
uncompressed hashes in the provisioning layer, and unpack models into a local
read-only directory. `ModelLayout::discover` handles the joint vocabulary and
split vocabulary forms. Append the resolved paths with
`ModelLayout::append_utility_args`. Use a distinct supervisor when changing
language direction. [Mozilla export layout](https://github.com/mozilla/translations/blob/main/pipeline/quantize/export.sh)

Build the helper separately from Chromium. The CI matrix builds pinned
Bergamot/Marian with CUDA disabled and static libraries. The x86-64 artifact
targets AVX2-class CPUs. ARM64 uses Marian's Ruy NEON backend. The Linux worker
installs a syscall filter before accepting page text. Windows production
builds use an MSVC static PCRE2 installation supplied through
`-DPETAL_PCRE2_ROOT=<prefix>`, for example a vcpkg `x64-windows-static-md` install.

## Browser integration

- Hook viewport updates to `submit` and `set_priority`. Associate request IDs
  with a document generation and ignore results from superseded documents.
- Launch the Windows native binary through a browser-owned broker using an
  AppContainer token without capabilities and a one-process, kill-on-close job.
  Pass only the stdio pipe handles and grant read access to the model assets.
  The native worker refuses to serve frames if these job and token checks fail.
  The supervisor must observe the actual worker PID or a broker that waits for
  its worker and exposes the worker's verified exit to the browser.
- Time model loading and inference with the real browser sandbox on supported
  hosts. Use Windows Task Manager or the OS metrics collector to separately
  measure steady-state browser overhead and model-process memory.
