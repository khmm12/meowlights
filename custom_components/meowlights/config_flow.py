"""Pair with a MeowLights server using a scoped invitation."""

from collections.abc import Mapping
from typing import Any

from aiohttp import ClientSession, DummyCookieJar
from homeassistant.config_entries import ConfigEntry, ConfigFlow, ConfigFlowResult
from homeassistant.helpers.selector import TextSelector
from probatio import Required, Schema

from .api import ApiError, Credential, MeowLightsApi
from .const import CONF_INVITATION, DOMAIN


class MeowLightsConfigFlow(ConfigFlow, domain=DOMAIN):
    """Configure one entry per permanent server ID."""

    VERSION = 1
    _redeemed: tuple[Credential, Credential] | None = None

    async def async_step_user(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """Pair a new server."""
        return await self._async_pair("user", user_input)

    async def async_step_reauth(self, entry_data: Mapping[str, Any]) -> ConfigFlowResult:
        """Ask for a fresh invitation for the existing server."""
        return await self.async_step_reauth_confirm()

    async def async_step_reauth_confirm(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """Replace credentials after verifying the same server ID."""
        return await self._async_pair("reauth_confirm", user_input, self._get_reauth_entry())

    async def async_step_reconfigure(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """Move an entry to a new endpoint or change its scope."""
        return await self._async_pair(
            "reconfigure", user_input, self._get_reconfigure_entry()
        )

    async def _async_pair(
        self,
        step_id: str,
        user_input: dict[str, Any] | None,
        entry: ConfigEntry | None = None,
    ) -> ConfigFlowResult:
        errors: dict[str, str] = {}
        if user_input is not None:
            try:
                invitation = Credential.from_invitation(user_input[CONF_INVITATION])
                async with ClientSession(
                    cookie_jar=DummyCookieJar(), trust_env=False
                ) as session:
                    # A transient snapshot failure must not consume a second
                    # invitation. Keep this pair in this flow only, never in UI data.
                    if self._redeemed is None or self._redeemed[0] != invitation:
                        credential = await MeowLightsApi(session, invitation).pair()
                        self._redeemed = invitation, credential
                    else:
                        credential = self._redeemed[1]
                    server_id, _ = await MeowLightsApi(session, credential).lights()
                    self._redeemed = None
            except ApiError as err:
                errors[CONF_INVITATION] = err.reason
            else:
                await self.async_set_unique_id(server_id)
                title = f"MeowLights ({credential.listen})"
                if entry is not None:
                    self._abort_if_unique_id_mismatch()
                    if entry.title != f"MeowLights ({entry.data['endpoint']['listen']})":
                        title = entry.title  # Preserve a user-assigned name.
                    return self.async_update_reload_and_abort(
                        entry, title=title, data=credential.as_data()
                    )
                self._abort_if_unique_id_configured()
                return self.async_create_entry(title=title, data=credential.as_data())
        return self.async_show_form(
            step_id=step_id,
            data_schema=Schema(
                {Required(CONF_INVITATION): TextSelector({"type": "password"})}
            ),
            errors=errors,
        )
