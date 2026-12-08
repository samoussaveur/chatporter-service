# ChatPorter service — alpha preview

Rust/Axum/PostgreSQL transport-request workflow for the [ChatPorter Flutter client](https://github.com/samoussaveur/chatporter-client).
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
- CHATPORTER_LISTEN_ADDR: bind address, defaults to loopback.
- CHATPORTER_DIRECTORY_SERVER_NAME: Matrix server name for local directory and activity access.
- CHATPORTER_SYNAPSE_ADMIN_TOKEN: optional server-side credential for account administration and Synapse directory access.

Run `cargo run --locked` to start the service and `cargo test --locked` for the automated tests. Startup applies
SQL migrations to the configured database; use a dedicated test database.
cp_users roles must be managed by a trusted deployment administrator. There
is no public endpoint that lets a client grant itself administrative rights.

The catalog is entirely synthetic: three invented demonstration entries.
No real location catalog, institution, person, credentials, backup, runtime
data or private document is included. Keep deployment catalogs private.

Request records and request exchanges are stored in PostgreSQL, not Matrix
E2EE rooms. Real institutional identity integration, durable offline queues, transport notifications
and production qualification remain outside this alpha preview.

## Demandes et API

Types de demande disponibles : transfert inter-service, prélèvement, matériel médical et aide au transfert. L’identification patient reste obligatoire pour les deux types de transfert. Elle est facultative pour les prélèvements et le matériel. Une demande de prélèvement peut enregistrer des destinations supplémentaires ordonnées. Les demandes historiques à destination unique restent lisibles avec le même format.

| API | Rôle |
| --- | --- |
| GET /api/health | Vérifier la disponibilité du service. |
| GET /api/me | Lire le rôle du compte Matrix connecté. |
| GET, POST /api/requests | Lire et créer les demandes. |
| GET /api/requests/{id} | Lire la demande, ses échanges et le nom du créateur (creator_name). |
| POST /api/requests/{id}/actions | Affecter, désaffecter, mettre en attente, reprendre, clôturer ou rouvrir selon le rôle et l’état. |
| POST /api/requests/{id}/messages | Participer aux échanges d’une demande active. |
| GET /api/archives | Consulter les archives, par jour, semaine, mois ou année. |
| GET /api/directory, GET /api/staff, GET ou POST /api/contacts | Annuaire, personnel et contacts. |
| GET /api/admin/access | Vérification de l’accès administrateur. |
| GET /api/admin/users, /api/admin/users/{id}/missions | Comptes filtrés avant pagination et références des missions actives affectées. |
| GET /api/admin/audit, /api/admin/overview | Journal filtrable et contrôles d’état horodatés. |
| POST /api/admin/roles, /api/admin/accounts | Gérer les rôles et comptes avec les droits Admin. |

Les mutations des demandes utilisent des clés d’idempotence et, pour les transitions, la version attendue de la demande. Les deux confirmations de suppression passent par les routes delete-prepare et delete-confirm sous /api/requests/{id}.

### Portée et critères de recherche

GET /api/requests avec status=mine utilise le compte de la session. Un compte standard retrouve ses créations. Les gestionnaires retrouvent leurs créations et leurs affectations actives sans doublon. Le paramètre states accepte une liste d’états séparés par des virgules. Les archives personnelles utilisent mine=true sur GET /api/archives et restent limitées aux créations du compte.

Les deux routes de liste acceptent origin, destination, kinds, timing, from et to. Les lieux utilisent les identifiants de service du catalogue. Destination couvre aussi les destinations supplémentaires. kinds est une liste de types séparés par des virgules. Les dates inclusives s’appliquent en heure de Paris, sur la création des demandes actives et la clôture des archives. Sur GET /api/requests, sort=appointment est disponible avec timing=scheduled. Le filtrage précède la pagination.

## Annuaire, contacts et interopérabilité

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
grouped in Europe/Paris time. The hourly view supports up to 7 days and
the daily view up to 93 days. Weekly, monthly and yearly views support
up to two years. Completion metrics follow the requests created in the
selected period. Open workload is measured when the report is generated.

Reports and CSV expose aggregates only. A fixed Paris hour/origin/destination-set/type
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

Pour une instance interne, configurer la [politique de salons privés Matrix](deployment/synapse/README.md).


### Console et indicateurs

Les comptes se filtrent par recherche, rôle et état. La liste locale marque l’état Matrix comme inconnu si la gestion Synapse est indisponible faute de configuration. Le journal unifie les changements de rôle et les opérations sur les comptes, avec filtres par période, action, compte et résultat. Une action confirmée renvoie la référence de son événement.

Le rapport d’activité agrège les départs, destinations et trajets. Une demande compte une seule fois dans la synthèse, puis une fois par service distinct dans la ventilation des destinations. Les règles de masquage s’appliquent aux flux et au CSV. Ajouter `compare=true` à l’export inclut la période précédente de même durée.

Les profils professionnels se lisent via `GET /api/professional-profiles/{id}` dans le même établissement. Les Admins les modifient avec `POST /api/admin/users/{id}/professional-profile` ou renseignent `job_title` et `service_name` à la création d’un compte. La migration additive 0006 ajoute les champs facultatifs et le journal.

## Support et signalements

Le service expose les tickets du Centre de support, ses quatre statuts, ses incidents liés et les pièces jointes privées. La consultation invitée se fait par référence et code privé, sans compte Matrix. Les notifications e-mail facultatives nécessitent un transport Sendmail configuré. Le traitement des images requiert FFmpeg disponible à `/usr/bin/ffmpeg`. Pour les uploads, la passerelle doit accepter environ 11 Mio de JSON sur `/api/support/attachments/stage`. La limite de la pièce jointe reste 8 Mio.

La migration 0012 remplit et indexe la date de clôture des archives de brancardage. La route de liste accepte `include_metrics=false` pour une page légère et `summary_only=true` pour les compteurs. Sans ces options, le format historique reste disponible.
