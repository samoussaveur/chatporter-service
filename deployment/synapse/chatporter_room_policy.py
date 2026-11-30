"""Enforce the private ChatPorter room policy on the homeserver."""

from synapse.module_api import NOT_SPAM, errors


class PrivateRooms:
    def __init__(self, config, api):
        self.api = api
        api.register_third_party_rules_callbacks(
            on_create_room=self.on_create_room,
            check_visibility_can_be_modified=self.check_visibility,
            check_threepid_can_be_invited=self.deny_external_invite,
        )
        api.register_spam_checker_callbacks(
            check_event_for_spam=self.check_event,
            user_may_invite=self.user_may_invite,
            user_may_join_room=self.user_may_join_room,
        )

    async def on_create_room(self, requester, request_content, is_requester_admin):
        initial_state = request_content.get("initial_state") or []
        if (
            request_content.get("visibility") == "public"
            or request_content.get("preset") == "public_chat"
            or any(
                self.exposes_room(event["type"], event["content"])
                for event in initial_state
            )
        ):
            raise errors.SynapseError(
                403, "Les salons publics sont désactivés.", errors.Codes.FORBIDDEN
            )
        request_content.setdefault("creation_content", {})["m.federate"] = False

    async def check_visibility(self, room_id, state_events, new_visibility):
        return new_visibility == "private"

    async def deny_external_invite(self, medium, address, state_events):
        return False

    async def user_may_invite(self, inviter_userid, invitee_userid, room_id):
        return NOT_SPAM if self.api.is_mine(invitee_userid) else errors.Codes.FORBIDDEN

    async def user_may_join_room(self, user_id, room_id, is_invited):
        return NOT_SPAM if is_invited and self.api.is_mine(user_id) else errors.Codes.FORBIDDEN

    async def check_event(self, event):
        if self.exposes_room(event.type, event.content):
            return errors.Codes.FORBIDDEN
        return NOT_SPAM

    @staticmethod
    def exposes_room(event_type, content):
        return (
            (event_type == "m.room.join_rules" and content.get("join_rule") != "invite")
            or (
                event_type == "m.room.history_visibility"
                and content.get("history_visibility") == "world_readable"
            )
            or (
                event_type == "m.room.guest_access"
                and content.get("guest_access") == "can_join"
            )
        )
