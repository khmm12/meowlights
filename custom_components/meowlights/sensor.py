"""A diagnostic sensor for the player session, separate from light power."""

from typing import Any

from homeassistant.components.sensor import SensorDeviceClass, SensorEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddEntitiesCallback

from . import MeowLightsConfigEntry
from .api import PLAYER_STATES, LightSnapshot
from .coordinator import MeowLightsCoordinator
from .entity import MeowLightsEntity, async_add_lights

PARALLEL_UPDATES = 0


async def async_setup_entry(
    hass: HomeAssistant, entry: MeowLightsConfigEntry, async_add_entities: AddEntitiesCallback
) -> None:
    """Set up diagnostic player states."""
    async_add_lights(entry, async_add_entities, MeowLightsPlayerState)


class MeowLightsPlayerState(MeowLightsEntity, SensorEntity):
    """Report actual player progress; entering RT does not imply playback."""

    _attr_device_class = SensorDeviceClass.ENUM
    _attr_entity_category = EntityCategory.DIAGNOSTIC
    _attr_translation_key = "player_state"
    _attr_options = list(PLAYER_STATES)
    _unrecorded_attributes = frozenset({"frames", "observed_at", "playable_effects"})

    def __init__(self, coordinator: MeowLightsCoordinator, light: LightSnapshot) -> None:
        super().__init__(coordinator, light, "player_state")

    @property
    def native_value(self) -> str | None:
        """Return the observed state of the player."""
        return light.state if (light := self.snapshot) is not None else None

    @property
    def extra_state_attributes(self) -> dict[str, Any] | None:
        """Expose the details needed to distinguish playback from controller mode."""
        if (light := self.snapshot) is None:
            return None
        return {
            "mode": light.mode,
            "surface": light.surface,
            "can_show": light.can_show,
            "session": light.session,
            "frames": light.frames,
            "effects_busy": light.effects_busy,
            "playable_effects": list(light.playable_effects),
            "observed_at": light.observed_at,
        }
