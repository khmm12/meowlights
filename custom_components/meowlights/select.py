"""Restore an explicit per-light preference without writing to the controller."""

from homeassistant.components.select import SelectEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddEntitiesCallback
from homeassistant.helpers.restore_state import (
    ExtraStoredData,
    RestoredExtraData,
    RestoreEntity,
)

from . import MeowLightsConfigEntry
from .api import LightSnapshot
from .const import POWER_ON_MODES
from .coordinator import MeowLightsCoordinator, command_error
from .entity import MeowLightsEntity, async_add_lights

PARALLEL_UPDATES = 0


async def async_setup_entry(
    hass: HomeAssistant, entry: MeowLightsConfigEntry, async_add_entities: AddEntitiesCallback
) -> None:
    """Set up the user-controlled power-on preferences."""
    async_add_lights(entry, async_add_entities, MeowLightsPowerOnMode)


class MeowLightsPowerOnMode(MeowLightsEntity, SelectEntity, RestoreEntity):
    """Remember a mode only after an explicit selection."""

    _attr_entity_category = EntityCategory.CONFIG
    _attr_translation_key = "power_on_mode"

    def __init__(self, coordinator: MeowLightsCoordinator, light: LightSnapshot) -> None:
        super().__init__(coordinator, light, "power_on_mode")

    async def async_added_to_hass(self) -> None:
        """Restore the preference even if its option is temporarily unavailable."""
        await super().async_added_to_hass()
        if (data := await self.async_get_last_extra_data()) is not None:
            mode = data.as_dict().get("mode")
            if mode in POWER_ON_MODES:
                self.coordinator.power_on_modes[self.uid] = mode

    @property
    def extra_restore_state_data(self) -> ExtraStoredData | None:
        """Retain RT across restarts even if it is currently hidden in the select."""
        if (mode := self.coordinator.power_on_modes.get(self.uid)) is not None:
            return RestoredExtraData({"mode": mode})
        return None

    @property
    def options(self) -> list[str]:
        """Hide the show option when this target cannot run the show."""
        return self.mode_options

    @property
    def current_option(self) -> str | None:
        """Keep the initial setting unset until selected by the user."""
        mode = self.coordinator.power_on_modes.get(self.uid)
        return mode if mode in self.options else None

    async def async_select_option(self, option: str) -> None:
        """Only update the preference; do not activate it on the controller."""
        if option not in self.options:
            raise command_error("invalid_mode")
        self.coordinator.power_on_modes[self.uid] = option
        self.async_write_ha_state()
