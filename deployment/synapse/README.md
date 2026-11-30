# Private Matrix rooms for ChatPorter

Synapse must receive the client listener only. Keep federation ports and the `/_matrix/federation` prefix inaccessible at the gateway. Merge `private-rooms.yaml` into the homeserver configuration and make `chatporter_room_policy.py` importable by the Synapse process, for example by mounting it under `/data` and setting `PYTHONPATH=/data`. Restart Synapse to load the settings and module. Merge existing module entries if applicable.

Before applying the policy to an existing homeserver, audit rooms for public directory listings, public join rules, world-readable history and external members. Correct existing room state explicitly before reopening access. The policy blocks future changes and requires local invitations. It preserves room data.

Run the integration check against a dedicated Synapse on port 8110 with server name `policy.chatporter.test`, using a fresh database and the shared registration secret passed through `CHATPORTER_POLICY_TEST_SECRET`. The test creates fictitious users and a private room.
