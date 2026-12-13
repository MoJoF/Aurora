//! Service worker страницы (`COMMUNICATION_V1.md` §8.1).
//!
//! Кэширует только оболочку приложения по версии сборки. Запросы `/api/…` идут всегда в сеть: переписка не
//! остаётся в кэше устройства. Новая версия ждёт (без `skipWaiting`); страница сообщает о ней и при «Обновить»
//! присылает `SKIP_WAITING`.

const VERSION = '__BUILD_VERSION__';
const CACHE = `aurora-shell-${VERSION}`;
const SHELL = [
  '/',
  '/app.js',
  '/styles.css',
  '/manifest.webmanifest',
  '/icons/icon.svg',
  '/icons/icon-192.png',
  '/icons/icon-512.png',
];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) => cache.addAll(SHELL))
      .catch(() => undefined),
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((key) => key !== CACHE).map((key) => caches.delete(key))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener('message', (event) => {
  if (event.data && event.data.type === 'SKIP_WAITING') {
    self.skipWaiting();
  }
});

self.addEventListener('fetch', (event) => {
  const request = event.request;
  if (request.method !== 'GET') {
    return;
  }
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) {
    return;
  }
  // Данные Авроры не кэшируются никогда.
  if (url.pathname.startsWith('/api/')) {
    return;
  }
  // Навигация: сначала сеть (страница — самое свежее), при отсутствии сети — оболочка из кэша.
  if (request.mode === 'navigate') {
    event.respondWith(
      fetch(request)
        .then((response) => {
          const copy = response.clone();
          void caches.open(CACHE).then((cache) => cache.put(request, copy));
          return response;
        })
        .catch(() => caches.match('/').then((cached) => cached ?? new Response('Нет связи с Авророй', {
          status: 503,
          headers: { 'Content-Type': 'text/plain; charset=utf-8' },
        }))),
    );
    return;
  }
  event.respondWith(
    caches.match(request).then((cached) => {
      if (cached) {
        return cached;
      }
      return fetch(request).then((response) => {
        if (response.ok) {
          const copy = response.clone();
          void caches.open(CACHE).then((cache) => cache.put(request, copy));
        }
        return response;
      });
    }),
  );
});

// Уведомления (отправку включает TASK-0090): нажатие открывает нужный диалог.
self.addEventListener('push', (event) => {
  let payload = {};
  try {
    payload = event.data ? event.data.json() : {};
  } catch {
    payload = {};
  }
  const title = payload.title || 'Аврора';
  const body = payload.body || '';
  const conversationId = payload.conversation_id || null;
  event.waitUntil(
    self.registration.showNotification(title, {
      body,
      icon: '/icons/icon-192.png',
      badge: '/icons/icon-192.png',
      data: { conversation_id: conversationId, url: payload.url || '/' },
      tag: conversationId ? `conversation-${conversationId}` : 'aurora',
    }),
  );
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const data = event.notification.data || {};
  const url = data.conversation_id
    ? `/?conversation=${encodeURIComponent(data.conversation_id)}`
    : data.url || '/';
  event.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then((clients) => {
      for (const client of clients) {
        if (new URL(client.url).origin === self.location.origin) {
          client.postMessage({ type: 'open-conversation', conversation_id: data.conversation_id });
          return client.focus();
        }
      }
      return self.clients.openWindow(url);
    }),
  );
});
