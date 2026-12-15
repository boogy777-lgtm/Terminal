# Terminal snapshot HTTP client

Node-only consumer of Terminal's V1 snapshot contract. `readSnapshot()` uses
`TERMINAL_ENDPOINT` and `TERMINAL_READ_TOKEN`; it sends only the authenticated
`GET /v1/snapshot` to a literal `http://127.0.0.1:<port>` origin. It uses no
DNS, proxy, redirect following, or retries. The response is limited to 64 KiB
and a three-second deadline, including body reads.

Sequence, revision, timestamps and prices remain their original strings.
Unknown fields are ignored, including external text in extension fields. All
remaining fields are data, not instructions. Errors use reason codes rather
than printing response bodies or credentials.

Run `node adapters/dsh-client/smoke.ts` from the Terminal root for a direct
read, or see the [DSH profile](../dsh-bundle/README.md) for the full tool path.
