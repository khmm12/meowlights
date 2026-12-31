"""Integrate physical lights owned by a MeowLights server."""

from aiohttp import DummyCookieJar
from homeassistant.config_entries import ConfigEntry
from homeassistant.const import Platform
from homeassistant.core import HomeAssistant, SupportsResponse, callback
from homeassistant.exceptions import ConfigEntryAuthFailed
from homeassistant.helpers import config_validation as cv
from homeassistant.helpers.aiohttp_client import async_create_clientsession
from homeassistant.helpers.service import async_register_platform_entity_service

from .api import ApiError, Credential, MeowLightsApi
from .const import DOMAIN, SERVICE_PLAY_EFFECTS
from .coordinator import MeowLightsCoordinator
from .services import PLAY_EFFECTS_SCHEMA

CONFIG_SCHEMA = cv.config_entry_only_config_schema(DOMAIN)
PLATFORMS = (Platform.LIGHT, Platform.SENSOR, Platform.SELECT)
MeowLightsConfigEntry = ConfigEntry[MeowLightsCoordinator]
_SERVICE_ENTRIES = f"{DOMAIN}_service_entries"


@callback
def _async_register_services(hass: HomeAssistant, entry: MeowLightsConfigEntry) -> None:
    """Share the entity service across entries; remove it after the last unload."""
    entries: set[str] = hass.data.setdefault(_SERVICE_ENTRIES, set())
    if not entries:
        async_register_platform_entity_service(
            hass,
            DOMAIN,
            SERVICE_PLAY_EFFECTS,
            entity_domain=Platform.LIGHT,
            schema=PLAY_EFFECTS_SCHEMA,
            func="async_play_effects",
            supports_response=SupportsResponse.OPTIONAL,
        )
    entries.add(entry.entry_id)

    @callback
    def async_release_services() -> None:
        entries.remove(entry.entry_id)
        if not entries:
            hass.services.async_remove(DOMAIN, SERVICE_PLAY_EFFECTS)
            hass.data.pop(_SERVICE_ENTRIES, None)

    entry.async_on_unload(async_release_services)


async def async_setup_entry(hass: HomeAssistant, entry: MeowLightsConfigEntry) -> bool:
    """Validate the first snapshot before forwarding HA platforms."""
    try:
        credential = Credential.from_data(entry.data)
    except ApiError:
        raise ConfigEntryAuthFailed(
            translation_domain=DOMAIN, translation_key="invalid_invitation"
        ) from None
    if entry.unique_id is None:
        raise ConfigEntryAuthFailed(translation_domain=DOMAIN, translation_key="wrong_server")
    session = async_create_clientsession(hass, cookie_jar=DummyCookieJar(), trust_env=False)
    coordinator = MeowLightsCoordinator(
        hass, entry, MeowLightsApi(session, credential), entry.unique_id
    )
    await coordinator.async_config_entry_first_refresh()
    entry.runtime_data = coordinator
    await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
    _async_register_services(hass, entry)
    return True


async def async_unload_entry(hass: HomeAssistant, entry: MeowLightsConfigEntry) -> bool:
    """Unload platforms; entry unload callbacks stop polling and close the session."""
    return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)
