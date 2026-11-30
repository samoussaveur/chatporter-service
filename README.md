# ChatPorter service — alpha preview

Rust/Axum/PostgreSQL transport-request workflow for the ChatPorter Twake fork.
Matrix validates access tokens; trusted local roles authorize workflow actions.
Database transactions, row locks and idempotency keys protect state changes.
UUIDs remain technical identifiers. Public references use a global sequence
and a Paris creation date: BR-HpC-001-22-09-2026, with no three-digit truncation.
Sequence gaps are allowed. The second migration adds references to old requests
without replacing their UUIDs or event histories.

## Local development

Use a dedicated PostgreSQL database and a Matrix test server. Set these locally:

- CHATPORTER_DATABASE_URL: PostgreSQL connection string.
- CHATPORTER_MATRIX_URL: Matrix homeserver base URL.
- CHATPORTER_PORT: local port, e.g. 8092 (8088 is deliberately excluded).
- CHATPORTER_WEB_ORIGIN: exact frontend origin for CORS.
- CHATPORTER_WEB_DIR: directory of the compiled frontend.

Run cargo run, cargo test and cargo clippy -- -D warnings. Startup applies
SQL migrations to the configured database; use a dedicated test database.
cp_users roles must be managed by a trusted deployment administrator. There
is no public endpoint that lets a client grant itself administrative rights.

The catalog is entirely synthetic: three invented demonstration entries.
No real location catalog, institution, person, credentials, backup, runtime
data or private document is included. Keep deployment catalogs private.

Request records and request exchanges are stored in PostgreSQL, not Matrix
E2EE rooms. Real institutional identity integration, durable offline queues, transport notifications
and production qualification remain outside this alpha preview.

## October 2026 additions

The authenticated personnel directory includes authorized local accounts even when
offline. Configure CHATPORTER_DIRECTORY_SERVER_NAME with the Matrix server name.
Personal contacts use Matrix account data when the client enables the ChatPorter
fallback. Administrators and regulators may delete a request in any state after two confirmations;
the server binds a short-lived challenge to the actor, request and version, retains
a minimal deletion audit and prevents retry resurrection. Migration 0003 is additive.

The HL7 v2.6 / FHIR R4 4.0.1 library extracts a synthetic patient/encounter/location
context. It is not wired to a live clinical system or the request form. No automatic
synchronization, XML, MLLP, persistence or full profile conformance is claimed.
See [INTEROPERABILITE.md](INTEROPERABILITE.md) for the accepted subset and limits.

License: AGPL-3.0, consistent with the Twake-based contribution.

## Administration and staff directory

Set CHATPORTER_DIRECTORY_SERVER_NAME and, for account lifecycle and the staff
directory, supply CHATPORTER_SYNAPSE_ADMIN_TOKEN through private server-side
configuration. Use a dedicated Synapse server for one institution. Keep its
administrative endpoints private. The role of a ChatPorter admin does not
grant direct Synapse administration rights. Account changes and role changes
are audited. Deactivation preserves business history, and permanent identity
erasure is not implemented. Migrations 0004 and 0005 are additive.

## Activity reports

Authenticated administrators and regulators of the configured Matrix server
can use `GET /api/activity/options`, `GET /api/activity` and
`GET /api/activity/export.csv`. Reports take inclusive `from` and `to` dates
and a `scale` (hour, day, week, month or year). Optional `origin`,
`destination` and `kind` parameters filter the request cohort. Dates are
grouped in Europe/Paris time.

Reports and CSV expose aggregates only. A fixed hour/origin/destination/type
cell needs at least ten requests for volume to be reported. Outcome and timing
metrics also require at least ten eligible completed requests and three
distinct contributors for both assignment and closure. Groups that contain a
suppressed cell inherit its suppression.


Specimen requests can provide an ordered `additional_destinations` list.
Each entry includes `name` and may carry a catalog `location`. The original
`destination` is still required and remains the first stop. Destination
filters match any structured destination, while each request contributes once
to the report total. Disclosure cells partition requests by their distinct
set of destination services.
