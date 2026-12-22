const DEFAULT_WINDOW_MS = 60_000;
const DEFAULT_MAX = 30;

// Best-effort, in-process limiter. Map живёт в Node-процессе и сбрасывается при рестарте.
// Ключ = "<bucket>:<ip>", так что разные эндпоинты лимитируются раздельно.
// Cleanup ленивый.
//
// Окно хранится вместе с метками: store общий для всех бакетов, поэтому prune
// обязан фильтровать каждый ключ его собственным windowMs. Иначе запрос к
// бакету с коротким окном стирал метки, которые ещё внутри окна длинного.
interface Bucket {
  windowMs: number;
  timestamps: number[];
}

const store = new Map<string, Bucket>();

function prune(now: number) {
  for (const [key, bucket] of store) {
    const filtered = bucket.timestamps.filter((t) => now - t < bucket.windowMs);
    if (filtered.length === 0) store.delete(key);
    else if (filtered.length !== bucket.timestamps.length) store.set(key, { windowMs: bucket.windowMs, timestamps: filtered });
  }
}

export interface RateLimitOptions {
  /** Окно в мс (по умолчанию 60_000). */
  windowMs?: number;
  /** Максимум запросов в окне (по умолчанию 30). */
  max?: number;
  /** Namespace ключа, чтобы лимиты эндпоинтов не пересекались. */
  bucket?: string;
}

export function checkRateLimit(
  ip: string,
  opts: RateLimitOptions = {},
  now: number = Date.now()
): { allowed: boolean; remaining: number; limit: number; windowMs: number; retryAfter?: number } {
  const windowMs = opts.windowMs ?? DEFAULT_WINDOW_MS;
  const max = opts.max ?? DEFAULT_MAX;
  const key = `${opts.bucket ?? "default"}:${ip}`;

  // Opportunistic cleanup так, чтобы Map не рос бесконечно.
  if (store.size > 5000) prune(now);

  const timestamps = (store.get(key)?.timestamps ?? []).filter((t) => now - t < windowMs);

  if (timestamps.length >= max) {
    store.set(key, { windowMs, timestamps });
    return { allowed: false, remaining: 0, limit: max, windowMs,
      retryAfter: Math.max(1, Math.ceil((timestamps[0] + windowMs - now) / 1000)) };
  }

  timestamps.push(now);
  store.set(key, { windowMs, timestamps });
  return { allowed: true, remaining: max - timestamps.length, limit: max, windowMs };
}

// Раньше отдавали X-RateLimit-Limit/Remaining/Reset, но это раскрывало точные
// пороги лимитера (подсказка злоумышленнику, как подстроиться под обход) и ничего
// не давало фронту — он их не читает. Прячем: наружу уходит только решение
// allowed, без заголовков. Сигнатура сохранена, чтобы роуты не трогать.
export function getRateLimitHeaders(ip: string, opts: RateLimitOptions = {}) {
  const { allowed, retryAfter } = checkRateLimit(ip, opts);
  return { allowed, retryAfter, headers: {} as Record<string, string> };
}
