YANDEX-01|Planned ArchiveStore adapter; no implementation or live account test exists yet; canonical contract is docs/Trading_Terminal_Specification.md sections 11.3-11.4.
YANDEX-02|Own OAuth registration; app-folder scope; platform AuthorizationProvider and CredentialProvider; no Aquilum client ID or source code is copied.
YANDEX-03|REST metadata/list/upload/download and operation status must map to typed capabilities/errors; scope, resource paths, redirects and expiring hrefs remain adapter concerns.
YANDEX-04|One Archive worker transfers immutable bounded segments and publishes the generation manifest last; sequential continuation uses the last verified generation.
YANDEX-05|The runtime archive coordinator owns durable tasks, retries and publication state; the adapter owns transport, not market semantics or a competing scheduler.
YANDEX-06|Use streamed copy/hash with reusable buffers and bounded queues; do not recursively load every historical file or synchronize a live SQLite database.
