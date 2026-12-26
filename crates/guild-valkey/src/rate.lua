local time = redis.call('TIME')
local now = tonumber(time[1]) * 1000000 + tonumber(time[2])
local full, longest, which = {}, 0, 0
for i, key in ipairs(KEYS) do
	local every, burst = tonumber(ARGV[2 * i - 1]), tonumber(ARGV[2 * i])
	full[i] = math.max(tonumber(redis.call('GET', key) or now), now) + every
	local wait = full[i] - every * burst - now
	if wait > longest then longest, which = wait, i end
end
if longest > 0 then return { which, longest } end
for i, key in ipairs(KEYS) do
	redis.call('SET', key, string.format('%.0f', full[i]), 'PX', math.ceil((full[i] - now) / 1000) + 1)
end
return { 0, 0 }
