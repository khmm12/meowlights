"""Shared entity identity and discovery for MeowLights platforms."""

from collections.abc import Callable

from homeassistant.core import callback
from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.entity import Entity
from homeassistant.helpers.entity_platform import AddEntitiesCallback
from homeassistant.helpers.update_coordinator import CoordinatorEntity

from . import MeowLightsConfigEntry
from .api import LightSnapshot
from .const import DOMAIN, POWER_ON_MODES
from .coordinator import MeowLightsCoordinator


@callback
def async_add_lights(
    entry: MeowLightsConfigEntry,
    async_add_entities: AddEntitiesCallback,
    entity_factory: Callable[[MeowLightsCoordinator, LightSnapshot], Entity],
) -> None:
    """Add newly visible UIDs; keep missing ones unavailable, with their registry IDs."""
    coordinator = entry.runtime_data
    added: set[str] = set()

    @callback
    def async_discover() -> None:
        new = [snapshot for uid, snapshot in coordinator.data.items() if uid not in added]
        if new:
            added.update(light.device_id for light in new)
            async_add_entities(entity_factory(coordinator, light) for light in new)

    entry.async_on_unload(coordinator.async_add_listener(async_discover))
    async_discover()


class MeowLightsEntity(CoordinatorEntity[MeowLightsCoordinator]):
    """An entity keyed by server and Twinkly UID, never by target alias."""

    _attr_has_entity_name = True

    def __init__(
        self, coordinator: MeowLightsCoordinator, light: LightSnapshot, kind: str
    ) -> None:
        super().__init__(coordinator, context=light.device_id)
        self.uid = light.device_id
        device_key = f"{coordinator.server_id}:{self.uid}"
        self._attr_unique_id = f"{device_key}:{kind}"
        self._attr_device_info = DeviceInfo(
            identifiers={(DOMAIN, device_key)},
            name=light.id,
            manufacturer="Twinkly",
        )

    @property
    def snapshot(self) -> LightSnapshot | None:
        """Look up current data, not the routing data from entity creation."""
        return self.coordinator.data.get(self.uid)

    @property
    def available(self) -> bool:
        """Separate a single unavailable controller from a server outage."""
        return super().available and (light := self.snapshot) is not None and light.available

    @property
    def mode_options(self) -> list[str]:
        """Only expose show mode on a target that is ready to follow RT."""
        return list(
            POWER_ON_MODES
            if (light := self.snapshot) and light.can_show
            else POWER_ON_MODES[:2]
        )
