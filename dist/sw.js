'use strict';

// Only the public shell and offline view. Keep API data and the reconnect probe live.
const cacheName = 'linkscope-offline-v13';
const files = [
  '/', '/epicycle.css', '/epicycle-shell.css', '/session.js', '/pwa.js', '/epicycle-shell.js',
  '/live.js', '/sigil.js', '/epicycle-paper.js', '/epicycle-node.js', '/epicycle.js',
  '/offline.html', '/theme.js', '/mark.svg?v=0ff04b4f', '/entry.css',
  '/fonts/jetbrains-mono-latin-300-normal.woff2', '/fonts/jetbrains-mono-latin-400-normal.woff2',
  '/fonts/jetbrains-mono-greek-300-normal.woff2',
];
self.addEventListener('install', (event) => {
  event.waitUntil((async () => {
    const cache = await caches.open(cacheName);
    await cache.addAll(files.map((url) => new Request(url, { cache: 'reload', credentials: 'omit' })));
    await self.skipWaiting();
  })());
});
self.addEventListener('activate', (event) => {
  event.waitUntil((async () => {
    const names = await caches.keys();
    await Promise.all(names.filter((name) => name.startsWith('linkscope-offline-') && name !== cacheName).map((name) => caches.delete(name)));
    await self.clients.claim();
  })());
});

// A reloaded document can request its scripts with the default cache mode.
// Keep all of that document's requests on the same side of a release.
const networkPages = new Set();
self.addEventListener('fetch', (event) => {
  const request = event.request;
  if (request.method !== 'GET') return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (event.replacesClientId) networkPages.delete(event.replacesClientId);
  const home = request.mode === 'navigate' && ['/', '/index.html'].includes(url.pathname);
  const reload = ['reload', 'no-cache', 'no-store'].includes(request.cache);
  const asset = url.pathname + url.search;
  if (!home && (!files.includes(asset) || reload || networkPages.has(event.clientId))) return;
  event.respondWith((async () => {
    const offline = () => caches.match('/offline.html', { cacheName });
    if (home && !self.navigator.onLine) return (await offline()) || Response.error();
    if (!home || (!reload && !url.search)) {
      const cached = await caches.match(home ? '/' : asset, { cacheName });
      if (cached) return cached;
    }
    if (!home) return fetch(request);
    try {
      const response = await fetch(request);
      if (response.status >= 500) return (await offline()) || response;
      if (event.resultingClientId) networkPages.add(event.resultingClientId);
      return response;
    } catch {
      return (await offline()) || Response.error();
    }
  })());
});
