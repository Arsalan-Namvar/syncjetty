# Ticket #13 verification

## Conditional remote rename correction

Name review and remote rename use Drive v2 together: `files.get` requests the JSON resource `etag`, and `files.patch` sends that exact strong entity tag as `If-Match` while modifying only `title`. Discovery, change replay, and inspection content downloads remain on Drive v3. A Drive `version` number is never used as an entity tag.

The provider retains inspection permissions when the resource entity tag is absent, weak, or malformed, but refuses a rename. It rechecks the same item's metadata, entity tag, and rename permission before PATCH. A stale precondition or any other unsuccessful PATCH returns an error without an unconditional retry. Successful renames still require complete sibling discovery and change replay before filesystem exposure.

### Focused automated checks

Commands:

```sh
cargo test --locked --lib google::name_metadata_tests && cargo test --locked --test name_conflicts
```

Both focused checks exited 0: six provider tests and three engine/FUSE/TUI tests passed, including `actual_name_resolution_panel`. Test verdicts were captured directly from the Cargo child process because the shell tool omitted runner output. No full suite was run.

The provider regressions exercise the production `Drive` methods against a local HTTP server: JSON entity tag with no HTTP ETag header, exact v2 title PATCH and `If-Match`, v2-to-entry field translation, absent/weak/malformed validators, an entity-tag-only concurrent change, removed rename permission, HTTP 412, and HTTP 500 without an unconditional retry. Existing engine/FUSE/TUI name-conflict regressions use a controlled adapter; they do not establish Google's server-side conditional enforcement.

### Live provider acceptance

The [Drive v2 File resource](https://developers.google.com/workspace/drive/api/reference/rest/v2/files) documents `etag`, `title`, parent references, `modifiedDate`, `fileSize`, and rename/download capabilities. The [v2 GET](https://developers.google.com/workspace/drive/api/reference/rest/v2/files/get) and [v2 PATCH](https://developers.google.com/workspace/drive/api/reference/rest/v2/files/patch) references document the matching routes and shared-drive parameter. These current references do not explicitly guarantee route-specific stale `If-Match` behavior. The [reported shared-drive folder condition failure](https://issuetracker.google.com/issues/574059444) also warns against assuming every stale condition returns HTTP 412; other failure statuses remain errors rather than permission to retry unconditionally.

In an explicitly authorized disposable My Drive folder on the test account, a fresh v2 JSON entity tag permitted a conditional rename (HTTP 200); the previous tag was then rejected (HTTP 412), and a fresh GET retained the successful name. A conditional content update was also rejected at final commit after a concurrent rename during request-body transfer, preserving the concurrent name and previous content checksum.

The corrected publisher-provisioned executable then completed `RenameRemote` through the public engine transport. Public state reported `Remote rename completed; sibling names revalidated`; the renamed mounted entry contained the exact expected bytes. Private before/after snapshots and redacted protocol observations are retained in the isolated live-session evidence directory. These observations cover My Drive on this account, not Shared Drives. No claim is made that every failed precondition returns 412.
