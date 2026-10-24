# Intégration SIH ChatPorter

SIH confirmé par le propriétaire : **Hôpital Manager, Softway Medical**. Premier lot backend validé le 24 octobre 2026 et implémenté dans `04-service/src/interop`.

## Ce qui peut être testé maintenant

Bibliothèque Rust, sans route publique, sans nouveau schéma ni service supplémentaire, sans déploiement. Aucun connecteur n’est lancé par l’application. Les deux adaptateurs convertissent les fixtures en un contexte patient/séjour/localisation commun ; aucun rapprochement patient par homonymie, aucune qualification INS, aucune mise à jour de demande.

FHIR : `FhirR4::decode(&bundle)` reçoit un Bundle fermé contenant un seul Encounter, son Patient et les Location référencées. Les références peuvent être relatives ou des fullUrl déjà présentes dans le Bundle ; rien n’est téléchargé automatiquement par ce convertisseur. Les identifiants exigent un système émetteur explicitement configuré. Les préfixes/suffixes de nom hors modèle sont refusés plutôt que supprimés silencieusement. Les noms, dates partielles et sexe administratif restent des informations de source ; les identifiants ne sont pas classés automatiquement IPP/INS. Les types et profils nationaux devront être convenus avec HM.

HL7 : `Hl7V26::decode(&er7)` lit un sous-ensemble ADT v2.6. Le résultat distingue application/facilité émettrices, MSH-10, événement et timestamps MSH-7/EVN-2. L’autorité CX doit correspondre exactement à une clé de Mapping ; un HD composite nécessite donc sa correspondance explicite. Aucun accusé d’écriture, déduplication durable ou stockage produit par ce convertisseur.

`FhirClient::new(base_https, bearer)` construit un client sans effectuer de requête. Seul un appel explicite à `read_bundle` déclenche la lecture de metadata et des pages du Bundle. L’accès HTTP loopback existe exclusivement dans les tests unitaires. Les références des ressources ne sont pas résolues automatiquement. Le client n’est ni un serveur FHIR, ni un mécanisme de synchronisation actif.

## Sous-ensemble accepté et refus explicites

| Élément | Pris en charge dans ce lot | Limites |
| --- | --- | --- |
| FHIR | R4 4.0.1 ; JSON `application/fhir+json` ; Patient, Encounter, Location | Pas de XML, R4B/R5, profil français certifié, $validate ou serveur FHIR complet |
| Bundle | collection/searchset, un Encounter pour la conversion ; références internes | Patient inactif, référence absente, plusieurs séjours ou lieux actifs : refus explicite |
| Lieux | site, unité, chambre et lit via physicalType `si/wa/ro/bd` et identifiants configurés | Pas de correspondance automatique avec le catalogue de déploiement ; autres types, dont bâtiment : refus explicite |
| HL7 | ADT A01/A02/A03/A08, structures ADT_A01/A02/A03 ; segments MSH/EVN/PID/PV1 | Autres versions, segments, annulations/fusions : refus explicite ; pas d’ingestion HM réelle |
| ER7 | Séparateurs déclarés ASCII distincts, répétitions, échappements F/S/R/E/T ; ASCII ou UTF-8 déclaré | Pas de Latin-1, échappements hexadécimaux/locaux, MLLP ou décodage de flux binaire |
| PID/PV1 | PID-3/5/7/8, PV1-19 et PV1-3 limité aux quatre premiers composants | Date de naissance année/mois/jour ; pas de TS complet pour cette date, sexe A/N non converti par supposition ; HD/PL/XPN complexes hors sous-ensemble |
| Temps HL7 | MSH-7 et EVN-2 complets avec offset explicite | Pas de fuseau inventé, fraction de seconde ni précision partielle pour ces timestamps |
| Séjour | A01/A02 → in-progress ; A03 → finished ; A08 ne suppose pas d’état | Aucun de ces événements ne modifie le statut d’une demande de brancardage |

Le modèle cible extrait les données utiles au contexte de transport ; il ne prétend pas conserver l’intégralité d’un dossier ou valider toutes les cardinalités du standard. Les messages avec des éléments hors sous-ensemble doivent être qualifiés à partir du contrat institutionnel avant extension, et non annoncés compatibles par défaut. Les données supplémentaires non utilisées ne sont pas un mécanisme de prescription.

## Bornes du client

HTTPS vérifié, redirections désactivées, origine et préfixe de base conservés pour chaque lien, identifiants URL/fragments refusés, chemins encodés refusés conservativement. Connect timeout 5 s, requête 10 s, réponse 1 Mio, quatre pages, 2 000 entrées ; parcours de hiérarchie de lieux borné à 16 ressources avec détection de cycle. Pas de payload ni jeton dans les erreurs retournées.

Aucune trace patient durable, file d’ingestion, clé de déduplication persistante, ACK de succès d’intégration ou modification métier n’est créée dans ce lot. Ces fonctions attendent l’étape de persistance et le profil HM ; ne pas brancher cette bibliothèque directement sur un flux de production en lui attribuant ces garanties.

## Exécuter les contrôles

Depuis la racine du projet :

```sh
cargo test --locked --manifest-path Cargo.toml
cargo clippy --locked --manifest-path Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path Cargo.toml --check
cargo build --locked --manifest-path Cargo.toml
```

Toutes les fixtures patient et localisations de ce dossier de tests sont fictives. Les fichiers HL7 conservent les retours chariot natifs ; `.gitattributes` exclut leur normalisation Git. Les tests réseau démarrent uniquement des serveurs éphémères loopback.
