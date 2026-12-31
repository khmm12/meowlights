"""Schema for MeowLights entity actions."""

from typing import Any

import probatio as vol

from .api import MAX_EFFECTS, MAX_SECONDS, MAX_SEED


def _integer(value: Any) -> int:
    if type(value) is not int:
        raise vol.Invalid("Expected an integer")
    return value


def _effect(value: Any) -> str:
    if not isinstance(value, str) or not value or value != value.strip():
        raise vol.Invalid("Expected a non-empty effect name")
    return value


_CUE = vol.Schema(
    {
        vol.Required("effect"): _effect,
        vol.Required("seconds"): vol.All(_integer, vol.Range(min=1, max=MAX_SECONDS)),
        vol.Optional("seed"): vol.All(_integer, vol.Range(min=0, max=MAX_SEED)),
    }
)


def _validate_effects(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, list) or not 1 <= len(value) <= MAX_EFFECTS:
        raise vol.Invalid("Expected a list of 1–16 effect cues")
    cues = [_CUE(cue) for cue in value]
    if sum(cue["seconds"] for cue in cues) > MAX_SECONDS:
        raise vol.Invalid("The effect list exceeds 120 seconds")
    return cues


PLAY_EFFECTS_SCHEMA = {vol.Required("effects"): _validate_effects}
