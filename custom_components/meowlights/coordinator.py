"""Poll MeowLights and coordinate commands for one server."""

import logging
from asyncio import Lock
from collections.abc import Awaitable, Callable
from datetime import timedelta
from typing import TypeVar

from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import (
    ConfigEntryAuthFailed,
    HomeAssistantError,
    ServiceValidationError,
)
from homeassistant.helpers.update_coordinator import DataUpdateCoordinator, UpdateFailed

from .api import AUTH_ERRORS, ApiError, LightSnapshot, MeowLightsApi
from .const import DOMAIN

_LOGGER = logging.getLogger(__name__)
_T = TypeVar("_T")


def command_error(reason: str) -> ServiceValidationError:
    """Describe why an operation cannot be requested for this light."""
    return ServiceValidationError(translation_domain=DOMAIN, translation_key=reason)


class MeowLightsCoordinator(DataUpdateCoordinator[dict[str, LightSnapshot]]):
    """Maintain the latest observed state, addressed by the physical UID."""

    def __init__(
        self, hass: HomeAssistant, entry: ConfigEntry, api: MeowLightsApi, server_id: str
    ) -> None:
        super().__init__(
            hass,
            _LOGGER,
            name=DOMAIN,
            config_entry=entry,
            update_interval=timedelta(seconds=5),
            always_update=False,
        )
        self.api = api
        self.server_id = server_id
        self.power_on_modes: dict[str, str] = {}
        self._command_locks: dict[str, Lock] = {}
        self._auth_error: str | None = None
        self._closed = False

    async def async_shutdown(self) -> None:
        """Prevent new commands as the config entry is being torn down."""
        self._closed = True
        await super().async_shutdown()

    async def _async_update_data(self) -> dict[str, LightSnapshot]:
        if self._auth_error is not None:
            raise ConfigEntryAuthFailed(
                translation_domain=DOMAIN, translation_key=self._auth_error
            )
        try:
            server_id, lights = await self.api.lights()
            if server_id != self.server_id:
                raise ApiError("wrong_server")
        except ApiError as err:
            if err.reason in AUTH_ERRORS or err.reason == "wrong_server":
                self._auth_error = err.reason
                raise ConfigEntryAuthFailed(
                    translation_domain=DOMAIN, translation_key=err.reason
                ) from None
            raise UpdateFailed(
                translation_domain=DOMAIN, translation_key=err.reason
            ) from None
        return lights

    def command_lock(self, uid: str) -> Lock:
        """Serialize writes only to the same physical light."""
        if uid not in self._command_locks:
            self._command_locks[uid] = Lock()
        return self._command_locks[uid]

    def require_light(self, uid: str) -> LightSnapshot:
        """Use only the current, reachable binding for this UID."""
        if (
            self._closed
            or self._auth_error is not None
            or not self.last_update_success
            or (light := self.data.get(uid)) is None
            or not light.available
            or not light.fresh
        ):
            raise command_error("device_unavailable")
        return light

    async def async_command(self, command: Callable[[], Awaitable[_T]]) -> _T:
        """Send a write once and reconcile via the authoritative snapshot."""
        try:
            result = await command()
        except ApiError as err:
            if err.reason in AUTH_ERRORS:
                self._auth_error = err.reason
            # A timeout or conflict may follow an applied command. Never replay it.
            await self.async_refresh()
            raise HomeAssistantError(
                translation_domain=DOMAIN, translation_key=err.reason
            ) from None
        await self.async_refresh()
        return result
