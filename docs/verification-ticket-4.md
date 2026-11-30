# Ticket #4 verification

## Real-provider conditional-write correction

Drive v3 metadata on the authorized test account omitted HTTP ETag. Inspection now uses the strong JSON resource `etag` returned with the same Drive v2 metadata. Existing ordinary-file replacement uses one streamed v2 `files.update` media PUT with the exact original `If-Match`; it never falls back to an unconditional update. Newly reserved identities still use v3 creation, followed by v2 inspection at the exact completed version and SHA256 verification.

Drive may infer an ordinary MIME type for a new `application/octet-stream` file. Only that create normalization is accepted; native Google conversion remains a conflict. The accepted type is persisted into the pending entry and listing so subsequent saves use the canonical type. Ambiguous creation still compares downloaded bytes to the immutable attempted upload before accepting completion.

Drive was also observed advancing output-only `version` after creation without changing its strong resource ETag, metadata, or bytes. Version-only discovery drift must defer to a fresh provider inspection. Mutation authorization requires the original unchanged strong ETag and unchanged baseline identity/name/type/parents/size/modified date; permission is checked again. This exception does not relax download/cache version validation or permit adoption of a changed validator.

The reusable streaming upload client avoids a 30-second response-header deadline that would truncate healthy long transfers. It retains HTTPS-only fixed-origin requests, disabled redirects, a 10-second connection limit, and a 24-hour total deadline. Upload response metadata is bounded to 8 MiB. There is no separate upload inactivity timeout; a stalled upload can occupy the worker until its total deadline.

### Provider protocol evidence

In a newly authorized disposable My Drive folder, fresh conditional v2 rename and media updates returned HTTP 200. Old tags returned HTTP 412. A 1 MiB content request was interrupted after its headers and first 4 KiB; a concurrent rename succeeded, and the later content commit returned HTTP 412. Readback preserved the concurrent name and previous SHA256. This is account-specific empirical evidence, not a universal Shared Drives or resumable-commit guarantee. See [protocol research](research/drive-conditional-writes.md) for cited contracts and limitations.

### Final automated verification

After the last code edit, all commands exited 0 with no compiler warnings:

| Command | Result |
|---|---|
| `cargo test --locked --lib google::upload_tests` | 17 passed |
| `cargo test --locked --test uploads` | 21 passed; real FUSE enabled |
| `cargo test --locked --test engine` | 3 passed |

Coverage includes missing/weak tags, stale mutation rejection, streaming beyond the metadata read timeout, exact completion version/hash, ordinary MIME normalization and subsequent saves, ambiguous creation, version maturation before/after local saves with intervening discovery, changed-tag and changed-metadata conflicts, permission denial, local-save process-death durability, offline retry, account isolation and generation ordering. No whole suite was run. Separate Standards and Spec reviews found no remaining correction findings; an identified response-header timeout was fixed before final checks.

### Final live mounted acceptance

The corrected publisher-provisioned executable ran against the explicitly authorized disposable My Drive folder on Wayland:

- Real mounted folder creation and nested `.txt` creation reached public `Uploaded` state. Independent Drive metadata/media reads verified the intended stable identities, parents, inferred `text/plain`, exact bytes and SHA256.
- A second save of the newly created file reached `Uploaded` at the same remote ID, exercising canonical MIME and provider version maturation.
- An independently edited remote file conflicted with a subsequent acknowledged local save. Public state retained a pending conflict; mounted local bytes and independent remote bytes each matched their respective versions.
- After stopping and restarting the daemon, the conflict persisted, the acknowledged local bytes were unchanged, and independent remote bytes remained intact.

Private before/after snapshots, protocol observations and expected-byte evidence are retained under the isolated live session's evidence directory. Previous diagnostic conflicts were not automatically cleared or retried unconditionally. This demonstrates the observed My Drive blockers are fixed; it does not certify Shared Drives, X11, production OAuth verification or a universal resumable-update contract.
