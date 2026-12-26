-- Relay, act I: a gold ribbon sweeps across the ice and falls to the tree base.
local tau = 2 * math.pi
local cos, sin, exp = math.cos, math.sin, math.exp
return function(x, y, z, u, t, seed)
    local a = tau * (t % 12) / 12
    local ice = (0.5 + 0.5 * cos(10*u - 4*y - a*2 + sin(9*y + a)))^3
    local dust = (0.5 + 0.5 * cos(53*x + 91*y + seed + 3*a))^14
    local path = 0.56 + 0.24 * sin(tau*u) - 0.46 * u^4
    local dy = y - path
    local head = a - tau * (0.08 + 0.40*u + 0.05*dy)
    local silk = exp(-24*dy*dy) * exp(22*(cos(head-0.42)-1))
    local gold = exp(34*(cos(head)-1)) * (0.33 + 0.67*exp(-16*dy*dy))
    local glow = silk + gold
    return 8+24*ice+231*glow, 27+59*ice+108*glow, 68+53*ice-35*gold, 36*dust+112*gold*gold
end
