# Limit streamed storage to My Drive

Syncjetty will support only each connected account's My Drive hierarchy to reduce product scope and maintenance, rather than hide shared-storage features or defer them to a later release. This supersedes [ADR-0003](0003-streaming-only-desktop-product.md)'s support for Workspace Shared Drives, the separate Shared with you section, and shortcut access to external targets. My Drive membership follows real parent ancestry, not ownership or sharing permissions; ordinary My Drive content shared with others remains supported.

## Consequences

- Remove both shared-storage features end to end, including navigation, synthetic mount directories, discovery, synchronization, search, pinning, and dedicated provider interfaces and state. Remove obsolete callers and assertions and align current product documentation with this boundary; hiding the sections or retaining dormant support is not sufficient.
- Shortcuts cannot expand supported storage. Preserve shortcuts to supported My Drive targets, requiring proven My Drive placement at every traversed target and retaining cycle detection. Omit shortcuts whose targets are outside My Drive; report unresolved ancestry as an incomplete scope check rather than treating it as proof of absence. Inspected ancestors are evidence, not additional browsable roots. Search and background changes obey the same boundary.
- Removing support does not delete or move cloud content, alter sharing permissions, or leave Shared Drive memberships. An item leaving supported scope is not authorization for a synchronized deletion.
- The product is unreleased, so the change targets fresh local state without an old-state migration or compatibility layer. This does not authorize automatically deleting existing development data.
- Other product commitments remain unchanged, including multiple accounts, offline My Drive access, and capability-based read-only behavior. The acknowledged-save and explicit-export guarantees in [ADR-0004](0004-durable-offline-streamed-filesystem.md) remain in force.
