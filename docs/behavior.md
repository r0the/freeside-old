# Behavior

- **One model, one instance:** If a different model is requested, Freeside
  waits up to `drainWaitSeconds` for running requests, stops the old Splash
  process group (`SIGTERM`, then `SIGKILL`), and starts the new model.
- **Queue:** FIFO; requests for the same loaded model are served
  concurrently, model switches are processed in order.
- **Errors:** Unknown model → `404 model_not_found`; model not downloaded → `409
  model_not_available` with a hint to use the status page; failed start → `503
  engine_failed`; upstream unreachable → `503 upstream_unavailable`; body too
  large → `413 request_too_large`.
- **Model downloads:** Freeside starts Splash in offline mode. At startup it
  checks all configured models for local availability without downloading; if
  a model is not present locally, the request fails immediately with `409`
  instead of waiting for a download. The status page shows local availability,
  download progress, finalization, and errors, and can start a separate
  Splash preparation process (download) without a timeout. A running check or
  download can be cancelled until finalization
  begins; the process is stopped and partial cache data is kept for the next
  attempt. Before the prepared model starts loading, its process is paused
  while the serving instance is drained and stopped, so two models do not load
  concurrently. Once preparation is complete, the model is marked available;
  the previous model is restarted only on the next request. The control
  actions (switch/download/cancel) are available on the local listener and
  for allowed WireGuard sources; the `X-Freeside-Action` header protects them
  against cross-site form requests. Host-level WireGuard and DynDNS
  configuration lives in `config.json` (edited by the app/operator) and is
  read at startup and on `SIGHUP`; the CLI validates and sends the reload.
  DDNS check/update triggers are local-listener only.
- **Bounded shutdown:** On `SIGINT`/`SIGTERM`, Freeside immediately marks
  itself as shutting down, rejects new/queued requests with `503
  shutting_down`, and stops accepting new connections. In-flight requests and
  SSE streams get up to `shutdown.graceSeconds`; then pending body reads,
  upstream requests and streams are cancelled/ended, Splash is stopped
  (`SIGTERM`, then `SIGKILL` after `splash.shutdownTimeoutSeconds`), and the
  state file is removed. See [streaming-io.md](streaming-io.md).
- **Bounded request/response streaming:** Request bodies are fully received
  and size-checked (`maxBodyBytes` -> `413 request_too_large`) before
  forwarding. Bodies up to 256 KiB stay in memory; larger bodies are spooled
  to a `0600` temporary file and streamed upstream, with top-level `model`
  alias rewrites performed incrementally. Responses are always streamed;
  non-SSE JSON model renaming, SSE line rewriting and usage/metrics observation
  are incremental and bounded. No live-tail upload streaming (Stage 2).
- **Header hygiene:** Outbound requests use an explicit client-header
  allowlist (`Content-Type`, `Content-Encoding`, single value each) and
  Freeside-managed framing/auth headers. All other client headers, including
  `Origin`, `Cookie`, forwarding headers and credentials, are dropped. See
  [header-forwarding.md](header-forwarding.md).
- **Robustness:** If the running Splash instance exits unexpectedly, Freeside
  marks the phase as failed, clears the current model, and the next request
  starts the model again. Orphaned Splash processes from the state file are
  cleaned up on startup if their command line matches Splash and the port.
  `SIGINT`/`SIGTERM` stops Splash cleanly.
- **Logs/statistics:** JSON Lines in `splash.logFile`, request statistics in
  `stats.jsonl` (90 days). No secrets or prompt content in logs.
- **State model:** all routing state lives in `RouterState`
  (`src/manager/state.rs`) with orthogonal aspects for the serving instance,
  per-model local availability, the single preparation job and shutdown;
  `Phase` and availability strings are derived views. See
  [state-model.md](state-model.md).
