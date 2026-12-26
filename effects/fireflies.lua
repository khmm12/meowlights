-- Fireflies • amber lights spiral up through a jade canopy. 10 second loop.
local tau = 2 * math.pi
local sin, cos, exp = math.sin, math.cos, math.exp
return function(x, y, z, u, t, seed)
    local a = tau * ((t % 10) / 10)
    local angle = tau * u
    local canopy = (0.5 + 0.5 * cos(2 * angle + 8 * y - 2 * a)) ^ 2
    local ribbon = 2 * angle + 11 * y - 4 * a + 0.7 * sin(angle + a)
    local swarm = (0.5 + 0.5 * cos(ribbon)) ^ 5
    local bead = (0.5 + 0.5 * sin(71 * x + 89 * y + 51 * z + 6 * a + seed)) ^ 11
    local light = swarm * (0.68 + 0.32 * bead) + 0.80 * bead
    local glint = exp(-8 * (1 - cos(ribbon))) * bead
    return 7 + 254 * light, 28 + 66 * canopy + 109 * light, 21 + 35 * canopy, 8 + 36 * light + 207 * glint
end
