"""Light entities controlled exclusively via MeowLights."""

from typing import Any

from homeassistant.components.light import (
    ATTR_BRIGHTNESS,
    ATTR_EFFECT,
    ATTR_RGBW_COLOR,
    ColorMode,
    LightEntity,
    LightEntityFeature,
)
from homeassistant.core import HomeAssistant, ServiceResponse
from homeassistant.helpers.entity_platform import AddEntitiesCallback

from . import MeowLightsConfigEntry
from .api import LightSnapshot
from .const import MODE_COLOR, MODE_OFF, MODE_SHOW, POWER_ON_MODES
from .coordinator import MeowLightsCoordinator, command_error
from .entity import MeowLightsEntity, async_add_lights

PARALLEL_UPDATES = 0


async def async_setup_entry(
    hass: HomeAssistant, entry: MeowLightsConfigEntry, async_add_entities: AddEntitiesCallback
) -> None:
    """Set up one light entity per physical target."""
    async_add_lights(entry, async_add_entities, MeowLightsLight)


class MeowLightsLight(MeowLightsEntity, LightEntity):
    """A Twinkly light with observed power, brightness and RGBW."""

    _attr_name = None
    _attr_supported_color_modes = {ColorMode.RGBW}
    _attr_supported_features = LightEntityFeature.EFFECT

    def __init__(self, coordinator: MeowLightsCoordinator, light: LightSnapshot) -> None:
        super().__init__(coordinator, light, "light")

    @property
    def is_on(self) -> bool | None:
        """Power is based on the observed controller mode, not player activity."""
        if (light := self.snapshot) is None or light.mode is None:
            return None
        return light.mode != MODE_OFF

    @property
    def brightness(self) -> int | None:
        """Convert the observed percentage to Home Assistant's level range."""
        if (light := self.snapshot) is None or light.brightness is None:
            return None
        return round(light.brightness * 255 / 100)

    @property
    def color_mode(self) -> ColorMode | None:
        """Color is adjustable in static mode; effects can expose brightness only."""
        if not self.is_on:
            return None
        if self.effect in ("effect", MODE_SHOW):
            return ColorMode.BRIGHTNESS
        return ColorMode.RGBW

    @property
    def rgbw_color(self) -> tuple[int, int, int, int] | None:
        """Do not advertise a stale stored color while rendering a show."""
        if (light := self.snapshot) is not None and light.mode == MODE_COLOR:
            return light.rgbw
        return None

    @property
    def effect_list(self) -> list[str]:
        """Expose the same manually selectable modes as the power-on preference."""
        return self.mode_options

    @property
    def effect(self) -> str | None:
        """Report an explicitly supported mode as the active HA effect."""
        if (light := self.snapshot) is not None and light.mode in self.mode_options:
            return light.mode
        return None

    async def async_turn_on(self, **kwargs: Any) -> None:
        """When already on, leave the mode alone unless explicitly requested."""
        mode = kwargs.get(ATTR_EFFECT)
        rgbw = kwargs.get(ATTR_RGBW_COLOR)
        brightness = kwargs.get(ATTR_BRIGHTNESS)
        if mode is not None and mode not in POWER_ON_MODES:
            raise command_error("invalid_mode")
        if rgbw is not None:
            if mode not in (None, MODE_COLOR):
                raise command_error("conflicting_modes")
            mode = MODE_COLOR
        async with self.coordinator.command_lock(self.uid):
            light = self.coordinator.require_light(self.uid)
            parameters: dict[str, Any] = {}
            if mode is None:
                # Only use the preference after observing that power is off. A manual
                # choice made since the last poll takes precedence over that preference.
                await self.coordinator.async_refresh()
                light = self.coordinator.require_light(self.uid)
                if light.mode is None:
                    raise command_error("unknown_mode")
                if brightness is None and light.mode != MODE_OFF:
                    return
                parameters["expected_on"] = light.mode != MODE_OFF
                if light.mode == MODE_OFF:
                    mode = self.coordinator.power_on_modes.get(self.uid)
                    if mode is None:
                        raise command_error("power_on_mode_required")
            if mode == MODE_SHOW and not light.can_show:
                raise command_error("show_unavailable")
            if mode is not None:
                parameters["mode"] = mode
            if brightness is not None:
                parameters["brightness"] = max(1, round(brightness * 100 / 255))
            if rgbw is not None:
                parameters["rgbw"] = rgbw
            if parameters:
                await self.coordinator.async_command(
                    lambda: self.coordinator.api.set_light(light, parameters)
                )

    async def async_turn_off(self, **kwargs: Any) -> None:
        """Switch off without sending any other light parameter."""
        async with self.coordinator.command_lock(self.uid):
            light = self.coordinator.require_light(self.uid)
            await self.coordinator.async_command(
                lambda: self.coordinator.api.set_light(light, {"mode": MODE_OFF})
            )

    async def async_play_effects(self, effects: list[dict[str, Any]]) -> ServiceResponse:
        """Play a cue list only in the currently running session, never start one."""
        async with self.coordinator.command_lock(self.uid):
            self.coordinator.require_light(self.uid)
            await self.coordinator.async_refresh()
            light = self.coordinator.require_light(self.uid)
            if (
                light.mode in (None, MODE_OFF)
                or light.state != "playing"
                or light.session is None
            ):
                raise command_error("not_playing")
            if light.effects_busy:
                raise command_error("effects_busy")
            if any(cue["effect"] not in light.playable_effects for cue in effects):
                raise command_error("effect_unavailable")
            return await self.coordinator.async_command(
                lambda: self.coordinator.api.play_effects(light, effects)
            )
