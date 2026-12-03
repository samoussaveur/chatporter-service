# Hporterchat Now · Service de brancardage

API Rust/Axum et PostgreSQL qui valide les sessions Matrix et gère le cycle des demandes de transport : création, affectation, mise en attente d’instruction, clôture, archives, rôles, audit et indicateurs d’activité.

> **Alpha de démonstration. Ne branchez ni base de production, ni comptes réels, ni flux patient.**

## Architecture

[`chatporter-client`](https://github.com/samoussaveur/chatporter-client) appelle l’API de brancardage et communique séparément avec Matrix pour la messagerie. Le service vérifie l’identité auprès du serveur Matrix configuré. PostgreSQL conserve les demandes, échanges métier et événements. Les échanges d’une demande ne sont pas des messages Matrix chiffrés de bout en bout.

## Démarrer en recette

1. Préparez une base PostgreSQL **dédiée à la recette** et un serveur Matrix/Synapse de test.
2. Renseignez les variables d’environnement locales. Ne committez ni identifiants ni jetons.
3. Démarrez le service. Au démarrage, les migrations s’appliquent à la base configurée.
4. Vérifiez `/api/health`, puis testez la connexion et les rôles avec des comptes fictifs. L’endpoint de santé seul ne prouve pas que toutes les dépendances sont disponibles.
5. Démarrez le client Flutter avec une URL d’API et une origine cohérentes.

| Variable | Rôle |
|---|---|
| `CHATPORTER_DATABASE_URL` | Connexion à PostgreSQL de recette |
| `CHATPORTER_MATRIX_URL` | URL du serveur Matrix de test |
| `CHATPORTER_WEB_ORIGIN` | Origine exacte du client web |
| `CHATPORTER_PORT` | Port d’écoute de recette, par exemple `8092`. Ne pas utiliser `8088`. |
| `CHATPORTER_LISTEN_ADDR` | Adresse d’écoute, `127.0.0.1` par défaut |
| `CHATPORTER_WEB_DIR` | Répertoire du client web compilé, si l’API le sert |
| `CHATPORTER_DIRECTORY_SERVER_NAME` | Serveur Matrix local utilisé par l’annuaire et les rapports |
| `CHATPORTER_SYNAPSE_ADMIN_TOKEN` | Jeton optionnel d’administration Synapse, uniquement côté serveur |

```bash
CHATPORTER_PORT=8092 cargo run --locked
# Depuis un autre terminal :
curl -fsS http://127.0.0.1:8092/api/health
```

## API et parcours

| Routes | Utilité |
|---|---|
| `/api/me`, `/api/directory`, `/api/contacts` | Session, annuaire et contacts |
| `/api/requests`, `/api/requests/{id}`, `/api/archives` | Création, consultation et historique |
| `/api/requests/{id}/actions`, `/api/requests/{id}/messages` | Transitions et échanges métier |
| `/api/activity`, `/api/activity/export.csv`, `/api/admin/…` | Rapports et administration selon les droits |

Les filtres `origin` et `destination` acceptent des identifiants de services séparés par des virgules. Le résultat expose un `total` filtré sur les demandes et les archives. Sur la liste des demandes, `counts` désigne des compteurs par état, distincts du total filtré. `sort=appointment` exige `timing=scheduled` ; `sort=oldest` permet le tri ancien d’abord.

Dans l’alpha, la visibilité des demandes est plus large que les droits de modification. Elle doit être resserrée et validée avant tout usage avec des données patient. Les adaptateurs HL7 v2.6 et FHIR R4 ne constituent pas une intégration SIH déployée. Voir [Interopérabilité](INTEROPERABILITE.md) et [politique des salons Synapse](deployment/synapse/README.md).

## Contrat métier et administration

- Les transferts inter-service et demandes d’aide au transfert exigent une identification patient fictive en recette. Elle est facultative pour les prélèvements et le matériel. Dans un prélèvement multi-destinations, `destination` reste la première étape et `additional_destinations` fournit les étapes suivantes dans l’ordre.
- Les UUID restent des identifiants techniques. La référence lisible combine un compteur global et la date de création à Paris (par exemple `BR-HpC-001-22-09-2026`). Le compteur peut présenter des sauts.
- Les écritures utilisent des clés d’idempotence. Les transitions vérifient aussi la version attendue. La suppression est réservée aux rôles autorisés, avec deux confirmations et un événement d’audit minimal.
- `status=mine` concerne les créations et, pour les gestionnaires, les affectations actives. `mine=true` dans les archives ne retient que les créations. Ces filtres ne remplacent pas un contrôle d’accès. Les dates de filtre sont inclusives, en heure de Paris ; le filtrage précède la pagination.
- L’administration des comptes Synapse nécessite une configuration dédiée. Gardez les routes d’administration Synapse privées et confiez les habilitations métier à un administrateur de confiance. La désactivation conserve l’historique ; elle n’efface pas définitivement une identité.
- Les rapports réservés aux administrateurs et régulateurs agrègent les volumes et les délais en heure de Paris. Les petits groupes sont masqués dans l’interface et le CSV. Une demande multi-destinations ne compte qu’une fois dans le total, mais apparaît dans la ventilation de chaque service distinct.

## Vérifier

```bash
cargo test --locked
cargo build --locked
```

Les tests d’intégration de recette doivent viser des services isolés. Pour signaler un problème, fournissez le SHA, l’environnement et des exemples fictifs, sans jeton ni identité patient.

## Licence

[AGPL-3.0](LICENSE).
