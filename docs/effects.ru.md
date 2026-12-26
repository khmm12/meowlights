[← MeowLights](../README.ru.md) · [English](effects.md)

Выполняй примеры из корня репозитория. В готовой сборке замени `./target/release/meowlights` на `./meowlights`.

# Напиши собственный эффект

```sh
./target/release/meowlights new effect aurora --lang lua
./target/release/meowlights preview aurora.lua --seconds 10 -o aurora.mp4
```

Измени `aurora.lua` и сохрани следующее превью под другим именем. Скрипт возвращает **одну функцию**. Движок вызывает её для каждой уникальной точки и передаёт время в секундах. Верни четыре конечных числа в порядке RGBW. Движок округлит значения и ограничит их диапазоном 0–255.

```lua
local tau = 2 * math.pi
return function(x, y, z, u, t, seed)
    local wave = (0.5 + 0.5 * math.cos(tau * (u + y - (t % 10) / 10))) ^ 4
    return 230 * wave, 55 + 55 * wave, 178 * (1 - wave), 32 * wave
end
```

- `y` — высота от основания (0) до макушки (1). `x` и `z` меняются от −1 до 1. На шторе `z = 0`.
- `u` — доля оборота вокруг ствола или положение слева направо на шторе. Используй периодическую функцию угла, чтобы не было шва.
- Вычисляй цвет из координат, `t` и `seed`, а не из счётчика вызовов. Между кадрами сохраняется одна Lua VM. Скрипту доступна `math` без `random` и `randomseed`. Нет `os`, `io`, `require`, `print` и загрузчиков кода.

Можно передать агенту [скилл](../skills/meowlights/SKILL.md) и описание, например: *«На тёмно-зелёной хвое вспыхивают янтарные огоньки и собираются в спираль»*. Агент пишет эффект, CLI его исполняет. В самом CLI нет языковой модели.

### Rust → WebAssembly

```sh
rustup target add wasm32-unknown-unknown
./target/release/meowlights new effect pulse
./target/release/meowlights build pulse.rs -o pulse.wasm
./target/release/meowlights preview pulse.wasm -o pulse.mp4
```

CLI содержит [SDK](../crates/sdk/src/lib.rs) и вызывает `rustc` напрямую. Собирай только проверенные исходники: ограничения среды исполнения не защищают этап компиляции. Для примеров `.rs` сначала собери `.wasm` или возьми готовые модули из архива.

| Исходник | Цикл | Движение |
| --- | ---: | --- |
| [Светлячки](../effects/fireflies.lua) | 10 с | Янтарный рой среди нефритовых ветвей |
| [Солнцестояние](../effects/solstice.rs) | 10 с | Золотая волна меняет ледяной цвет на малиновый |
| [Девятый вал](../effects/tide.rs) | 8 с | Жемчужный гребень спускается по зелёным волнам |
| [Ленты](../effects/ribbons.rs) | 6 с | Тёплые нити закручиваются на шёлковом фоне |
