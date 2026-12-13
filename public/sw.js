const BUILD_VERSION = '__SW_BUILD_VERSION__';
const PRECACHE_URLS = __SW_PRECACHE_URLS__;
const RAW_ASSETS_CDN_ORIGIN = '__SW_ASSETS_CDN_ORIGIN__';
const ASSETS_CDN_ORIGIN = RAW_ASSETS_CDN_ORIGIN !== ('__SW_' + 'ASSETS_CDN_ORIGIN__') ? RAW_ASSETS_CDN_ORIGIN : '';

const IS_STAMPED = BUILD_VERSION !== ('__SW_' + 'BUILD_VERSION__') && Array.isArray(PRECACHE_URLS);
const SHELL_CACHE = `tap-color-shell-${BUILD_VERSION}`;
const CATALOG_CACHE = 'tap-color-catalog-v1';
const ARTWORK_CACHE = 'tap-color-artworks-v1';

const MAX_CATALOG_ENTRIES = 160;
const MAX_ARTWORK_ENTRIES = 120;

async function trimCache(cacheName, maxEntries) {
  const cache = await caches.open(cacheName);
  const keys = await cache.keys();
  const excess = keys.length - maxEntries;
  if (excess > 0) {
    for (let i = 0; i < excess; i++) {
      await cache.delete(keys[i]);
    }
  }
}

async function putLru(cacheName, request, response, maxEntries) {
  const cache = await caches.open(cacheName);
  // Delete and re-put so recently used entries move to the end of cache.keys()
  await cache.delete(request);
  await cache.put(request, response);
  await trimCache(cacheName, maxEntries);
}

self.addEventListener('install', (event) => {
  if (!IS_STAMPED) {
    self.skipWaiting();
    return;
  }

  const urls = Array.from(new Set(PRECACHE_URLS));
  event.waitUntil((async () => {
    const cache = await caches.open(SHELL_CACHE);
    try {
      await cache.addAll(urls);
    } catch (_) {
      await Promise.allSettled(
        urls.map(async (url) => {
          try {
            await cache.add(url);
          } catch (_) {
            // Skip any optional file that fails during install
          }
        })
      );
    }
    await self.skipWaiting();
  })());
});

self.addEventListener('activate', (event) => {
  event.waitUntil((async () => {
    const names = await caches.keys();
    await Promise.all(
      names
        .filter((name) => name.startsWith('tap-color-shell-') && name !== SHELL_CACHE)
        .map((name) => caches.delete(name))
    );
    await self.clients.claim();
  })());
});

self.addEventListener('message', (event) => {
  if (event.data && event.data.type === 'SKIP_WAITING') {
    self.skipWaiting();
  }
});

async function handleNavigation(request) {
  try {
    const networkRes = await fetch(request);
    if (networkRes && networkRes.ok) {
      const cache = await caches.open(SHELL_CACHE);
      cache.put('/index.html', networkRes.clone()).catch(() => {});
    }
    return networkRes;
  } catch (_) {
    const shell = await caches.open(SHELL_CACHE);
    const cached = (await shell.match('/index.html')) || (await shell.match('/'));
    if (cached) return cached;
    return new Response('Offline — please reconnect to load Coloring Studio.', {
      status: 503,
      headers: { 'Content-Type': 'text/plain; charset=utf-8' },
    });
  }
}

async function handleNetworkFirst(request, cacheName, maxEntries, timeoutMs = 4000) {
  const cache = await caches.open(cacheName);
  const controller = new AbortController();
  const timeoutId = setTimeout(() => controller.abort(), timeoutMs);

  let networkRes = null;
  try {
    networkRes = await fetch(request, {
      cache: 'no-cache',
      signal: controller.signal,
    });
    if (networkRes && networkRes.ok) {
      await putLru(cacheName, request, networkRes.clone(), maxEntries);
      return networkRes;
    }
  } catch (_) {
    // Fall back to cached manifest if network fails or times out
  } finally {
    clearTimeout(timeoutId);
  }

  const cached = await cache.match(request);
  if (cached) return cached;
  return networkRes || new Response('', { status: 504 });
}

async function handleStaleWhileRevalidate(request, cacheName, maxEntries) {
  const cache = await caches.open(cacheName);
  const cached = await cache.match(request);

  const networkPromise = fetch(request)
    .then(async (networkRes) => {
      if (networkRes && networkRes.ok) {
        await putLru(cacheName, request, networkRes.clone(), maxEntries);
      }
      return networkRes;
    })
    .catch(() => null);

  if (cached) {
    return cached;
  }
  const res = await networkPromise;
  return res || new Response('', { status: 504 });
}

async function handleCacheFirst(request, cacheName, maxEntries = 0) {
  const cache = await caches.open(cacheName);
  const cached = await cache.match(request);
  if (cached) {
    if (maxEntries > 0) {
      // Refresh LRU position in background without delaying response
      putLru(cacheName, request, cached.clone(), maxEntries).catch(() => {});
    }
    return cached;
  }

  const networkRes = await fetch(request);
  if (networkRes && networkRes.ok) {
    if (maxEntries > 0) {
      await putLru(cacheName, request, networkRes.clone(), maxEntries);
    } else {
      await cache.put(request, networkRes.clone());
    }
  }
  return networkRes;
}

self.addEventListener('fetch', (event) => {
  if (!IS_STAMPED) return;

  const { request } = event;
  if (request.method !== 'GET') return;

  const url = new URL(request.url);
  if (url.origin !== self.location.origin && (!ASSETS_CDN_ORIGIN || url.origin !== ASSETS_CDN_ORIGIN)) return;

  if (request.mode === 'navigate') {
    event.respondWith(handleNavigation(request));
    return;
  }

  const pathname = url.pathname;

  // 1. Catalog index -> Network-First (4s timeout) so newly added photos appear immediately on reload
  if (pathname.endsWith('/assets/converted/manifest.json')) {
    event.respondWith(handleNetworkFirst(request, CATALOG_CACHE, MAX_CATALOG_ENTRIES, 4000));
    return;
  }

  // 2. Gallery thumbnails -> Stale-While-Revalidate
  if (
    pathname.includes('/assets/paint_by_number/') ||
    pathname.includes('/assets/diamond_art_only/')
  ) {
    event.respondWith(handleStaleWhileRevalidate(request, CATALOG_CACHE, MAX_CATALOG_ENTRIES));
    return;
  }

  // 2. Converted artwork payloads (JSON, line-art PNG, color reveal JPG) -> Cache-First + LRU
  if (pathname.includes('/assets/converted/')) {
    event.respondWith(handleCacheFirst(request, ARTWORK_CACHE, MAX_ARTWORK_ENTRIES));
    return;
  }

  // 3. App shell (Vite assets, WASM pkg, icons, manifest) -> Cache-First in SHELL_CACHE
  if (
    pathname.startsWith('/assets/') ||
    pathname.startsWith('/pkg/') ||
    pathname.startsWith('/icons/') ||
    pathname === '/manifest.webmanifest'
  ) {
    event.respondWith(handleCacheFirst(request, SHELL_CACHE, 0));
  }
});
