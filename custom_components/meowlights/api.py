"""Pinned HTTPS transport and data models for the MeowLights light API."""

from __future__ import annotations

import json
import re
from base64 import b64decode
from collections.abc import Mapping
from dataclasses import dataclass, field, replace
from hashlib import sha256
from ipaddress import IPv4Address
from math import inf, isfinite
from time import time
from typing import Any, TypeGuard, cast

from aiohttp import (
    ClientError,
    ClientSession,
    ClientTimeout,
    Fingerprint,
    ServerFingerprintMismatch,
)
from cryptography import x509

_DIGEST = re.compile(r"[0-9a-f]{64}")
_LISTEN = re.compile(r"([0-9.]+):([0-9]{1,5})")
_TARGET = re.compile(r"[a-z][a-z0-9_-]{0,31}")
_MAX_RESPONSE_BYTES = 1 << 20
_MAX_OBSERVATION_AGE = 30
SURFACES = ("linear", "unmapped", "2d", "3d")
PLAYER_STATES = ("idle", "playing", "starting", "stopping", "failed")
MAX_EFFECTS = 16
MAX_SECONDS = 120
MAX_SEED = 2**32 - 1


class ApiError(Exception):
    """A public error reason, without transport details or response bodies."""

    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


@dataclass(frozen=True, slots=True)
class Credential:
    """An invitation or redeemed grant, in the server's credential format."""

    listen: str
    certificate: str
    grant_id: str = field(repr=False)
    token: str = field(repr=False)
    pin: bytes = field(repr=False)

    @classmethod
    def from_data(cls, data: Mapping[str, Any]) -> Credential:
        """Validate the credential before issuing any HTTP request."""
        try:
            if set(data) != {"endpoint", "id", "token"}:
                raise ValueError
            endpoint = data["endpoint"]
            if not isinstance(endpoint, dict) or set(endpoint) != {"listen", "certificate"}:
                raise ValueError
            listen = endpoint["listen"]
            match = _LISTEN.fullmatch(listen)
            if not match or int(match[2]) == 0 or int(match[2]) > 65535:
                raise ValueError
            ip = IPv4Address(match[1])
            if ip.is_unspecified or ip.is_multicast or int(ip) == 0xFFFFFFFF:
                raise ValueError
            cert = endpoint["certificate"]
            if not isinstance(cert, str) or not 1 <= len(cert) <= 32768:
                raise ValueError
            der = b64decode(cert, validate=True)
            x509.load_der_x509_certificate(der)
            if not _is_digest(data["id"]) or not _is_digest(data["token"]):
                raise ValueError
        except (TypeError, ValueError):
            raise ApiError("invalid_invitation") from None
        return cls(listen, cert, data["id"], data["token"], sha256(der).digest())

    @classmethod
    def from_invitation(cls, invitation: str) -> Credential:
        """Parse the pasted JSON without echoing it back."""
        try:
            if len(invitation) > 65536:
                raise ValueError
            data = json.loads(invitation, object_pairs_hook=_unique_keys)
            if not isinstance(data, dict):
                raise ValueError
        except (ValueError, RecursionError):
            raise ApiError("invalid_invitation") from None
        return cls.from_data(data)

    def as_data(self) -> dict[str, Any]:
        """Serialize the redeemed grant for a config entry."""
        return {
            "endpoint": {"listen": self.listen, "certificate": self.certificate},
            "id": self.grant_id,
            "token": self.token,
        }


def _unique_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    data = dict(pairs)
    if len(data) != len(pairs):
        raise ValueError
    return data


def _is_digest(value: Any) -> TypeGuard[str]:
    return isinstance(value, str) and _DIGEST.fullmatch(value) is not None


def _is_int(value: Any, minimum: int, maximum: int) -> bool:
    return type(value) is int and minimum <= value <= maximum


def _is_text(value: Any) -> bool:
    return isinstance(value, str) and bool(value)


@dataclass(frozen=True, slots=True)
class LightSnapshot:
    """One physical light and its current command routing and observed state."""

    device_id: str
    id: str
    instance: str
    available: bool
    surface: str
    can_show: bool
    state: str
    session: str | None
    frames: int
    effects_busy: bool
    playable_effects: tuple[str, ...]
    mode: str | None
    brightness: int | None
    rgbw: tuple[int, int, int, int] | None
    observed_at: int | float | None

    @property
    def fresh(self) -> bool:
        """Do not use cached power state to select a mode for an old binding."""
        return (
            self.observed_at is not None
            and abs(time() - self.observed_at) <= _MAX_OBSERVATION_AGE
        )

    @classmethod
    def from_data(cls, item: dict[str, Any]) -> LightSnapshot:
        """Reject malformed snapshots rather than issuing a misrouted command."""
        if not isinstance(item, dict):
            raise ValueError
        device_id, target, instance = item["device_id"], item["id"], item["instance"]
        mode, session, brightness, rgbw, observed_at = (
            item[key] for key in ("mode", "session", "brightness", "rgbw", "observed_at")
        )
        effects = item["playable_effects"]
        if (
            not _is_text(device_id)
            or not isinstance(target, str)
            or not _TARGET.fullmatch(target)
            or not _is_text(instance)
            or any(
                type(item[key]) is not bool
                for key in ("available", "can_show", "effects_busy")
            )
            or item["surface"] not in SURFACES
            or item["state"] not in PLAYER_STATES
            or not _is_int(item["frames"], 0, 2**64 - 1)
            or (mode is not None and not _is_text(mode))
            or (session is not None and not _is_text(session))
            or (brightness is not None and not _is_int(brightness, 1, 100))
            or (
                rgbw is not None
                and (
                    not isinstance(rgbw, list)
                    or len(rgbw) != 4
                    or not all(_is_int(v, 0, 255) for v in rgbw)
                )
            )
            or (
                observed_at is not None
                and (
                    type(observed_at) not in (int, float)
                    or not 0 <= observed_at <= 2**64 - 1
                    or not isfinite(observed_at)
                )
            )
            or not isinstance(effects, list)
            or not all(_is_text(effect) for effect in effects)
        ):
            raise ValueError
        light = cls(
            device_id,
            target,
            instance,
            item["available"],
            item["surface"],
            item["can_show"],
            item["state"],
            session,
            item["frames"],
            item["effects_busy"],
            tuple(effects),
            mode,
            brightness,
            cast(tuple[int, int, int, int], tuple(rgbw)) if rgbw is not None else None,
            observed_at,
        )
        if light.available and (mode is None or not light.fresh):
            return replace(light, available=False, can_show=False)
        return light


_HTTP_ERRORS = {
    400: "invalid_command",
    401: "invalid_auth",
    403: "forbidden",
    404: "conflict",
    408: "timeout",
    409: "conflict",
    413: "invalid_command",
    502: "unavailable",
    503: "unavailable",
    504: "timeout",
}
AUTH_ERRORS = ("invalid_auth", "certificate_changed")


class MeowLightsApi:
    """Make JSON POSTs over a connection pinned to the invited leaf certificate."""

    def __init__(self, session: ClientSession, credential: Credential) -> None:
        self._session = session
        self._base_url = f"https://{credential.listen}/v1"
        self._fingerprint = Fingerprint(credential.pin)
        self._authorization = f"Bearer {credential.grant_id}.{credential.token}"
        self._credential = credential

    async def _post(
        self, path: str, data: dict[str, Any], *, timeout: int = 15
    ) -> dict[str, Any]:
        try:
            async with self._session.post(
                f"{self._base_url}/{path}",
                json=data,
                headers={"Authorization": self._authorization},
                ssl=self._fingerprint,
                allow_redirects=False,
                timeout=ClientTimeout(total=timeout, ceil_threshold=inf),
            ) as response:
                if response.status != 200:
                    raise ApiError(_HTTP_ERRORS.get(response.status, "unexpected_response"))
                body = bytearray()
                async for chunk in response.content.iter_chunked(65536):
                    body += chunk
                    if len(body) > _MAX_RESPONSE_BYTES:
                        raise ApiError("unexpected_response")
                result = json.loads(body)
        except ServerFingerprintMismatch:
            raise ApiError("certificate_changed") from None
        except TimeoutError:
            raise ApiError("timeout") from None
        except ClientError:
            raise ApiError("cannot_connect") from None
        except (ValueError, RecursionError):
            raise ApiError("unexpected_response") from None
        if not isinstance(result, dict) or result.get("ok") is not True:
            raise ApiError("unexpected_response")
        return result

    async def pair(self) -> Credential:
        """Redeem the invitation for a permanent lights grant."""
        result = await self._post("pair", {})
        if result.get("role") != "lights":
            raise ApiError("forbidden")
        if not _is_digest(token := result.get("token")):
            raise ApiError("unexpected_response")
        return replace(self._credential, token=token)

    async def lights(self) -> tuple[str, dict[str, LightSnapshot]]:
        """Read all and only the lights visible to this grant."""
        result = await self._post("lights", {}, timeout=12)
        server_id = result.get("server_id")
        if not _is_digest(server_id) or not isinstance(result.get("lights"), list):
            raise ApiError("unexpected_response")
        lights: dict[str, LightSnapshot] = {}
        targets: set[str] = set()
        for item in result["lights"]:
            try:
                light = LightSnapshot.from_data(item)
            except (KeyError, ValueError):
                raise ApiError("unexpected_response") from None
            if light.device_id in lights or light.id in targets:
                raise ApiError("unexpected_response")
            lights[light.device_id] = light
            targets.add(light.id)
        return server_id, lights

    async def set_light(self, light: LightSnapshot, parameters: dict[str, Any]) -> None:
        """Send exactly one command with the current UID and instance guards."""
        await self._post(
            f"targets/{light.id}/light",
            {**parameters, "instance": light.instance, "device_id": light.device_id},
        )

    async def play_effects(
        self, light: LightSnapshot, effects: list[dict[str, Any]]
    ) -> dict[str, Any]:
        """Return the accepted cue list with the resolved seeds."""
        result = await self._post(
            f"targets/{light.id}/play_effects",
            {"instance": light.instance, "session": light.session, "effects": effects},
        )
        received = result.get("effects")
        total = sum(cue["seconds"] for cue in effects)
        if (
            result.get("session") != light.session
            or not _is_int(result.get("seconds"), total, total)
            or not isinstance(received, list)
            or len(received) != len(effects)
        ):
            raise ApiError("unexpected_response")
        for original, cue in zip(effects, received, strict=True):
            if (
                not isinstance(cue, dict)
                or cue.get("effect") != original["effect"]
                or not _is_int(cue.get("seconds"), original["seconds"], original["seconds"])
                or not _is_int(cue.get("seed"), 0, MAX_SEED)
                or ("seed" in original and cue["seed"] != original["seed"])
            ):
                raise ApiError("unexpected_response")
        return {
            "ok": True,
            "session": light.session,
            "seconds": total,
            "effects": [
                {key: cue[key] for key in ("effect", "seconds", "seed")} for cue in received
            ],
        }
