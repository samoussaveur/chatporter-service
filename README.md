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
E2EE rooms. Institutional identity integration, clinical-system connectors,
durable offline queues, transport notifications and production qualification
are outside this alpha preview.

License: AGPL-3.0, consistent with the Twake-based contribution.
