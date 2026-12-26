-- Relay, act II: the ribbon winds up the fir and leaves a star at its tip.
local tau = 2 * math.pi
local cos, sin, exp = math.cos, math.sin, math.exp
return function(x, y, z, u, t, seed)
    local a = tau * (t % 12) / 12
    local ice = (0.5 + 0.5 * cos(tau*u + 8*y - a*2))^3
    local dust = (0.5 + 0.5 * cos(39*x + 91*y + 67*z + seed + 3*a))^14
    local arc = tau*u - 10*y - 3*a
    local head = a - tau * (0.48 + 0.40*y + 0.035*sin(arc))
    local gold = exp(21*(cos(head)-1)) * (0.7 + 0.3*cos(arc))
    local tail = exp(12*(cos(head-0.42)-1)) * (0.5 + 0.5*cos(arc))^2
    local star = exp(-19*(1-y)) * exp(17*(cos(a-0.91*tau)-1))
    local glow = gold + tail + star
    return 9+16*ice+242*glow, 41+54*ice+110*glow, 57+48*ice-32*gold, 41*dust+73*gold^2+122*star
end
