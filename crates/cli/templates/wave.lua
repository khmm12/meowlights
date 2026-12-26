-- t is seconds. The loop is 10 seconds; the output is RGBW, not wire order.
local tau = 2 * math.pi
return function(x, y, z, u, t, seed)
    local wave = (0.5 + 0.5 * math.cos(tau * (u + 1.5 * y - (t % 10) / 10))) ^ 4
    return 230 * wave, 55 + 55 * wave, 178 * (1 - wave), 32 * wave
end
