-- A soft gold ribbon rolls from crown to base, leaving the next scene behind it.
local function ease(t)
    t = math.min(1, math.max(0, t))
    return t * t * (3 - 2 * t)
end

return function(x, y, z, u, p, from, to)
    local t = ease((p - 0.65 * (1 - y)) / 0.35)
    local gold = 4 * t * (1 - t)
    local a, b = (1 - t) * (1 - gold), t * (1 - gold)
    return a * from.r + b * to.r + 150 * gold,
           a * from.g + b * to.g +  65 * gold,
           a * from.b + b * to.b +   8 * gold,
           a * from.w + b * to.w +  25 * gold
end
