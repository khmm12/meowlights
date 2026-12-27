return function(x, y, z, u, p, from, to)
    -- Match dusk.shader.rs: fade out to black, then fade in from black.
    local source = p < 0.5 and from or to
    local gain = math.abs(2 * p - 1)
    return source.r * gain, source.g * gain, source.b * gain, source.w * gain
end
