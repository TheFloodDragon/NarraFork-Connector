/* The registration itself is the marker. It never controls either test page. */
self.addEventListener('install', event => event.waitUntil(self.skipWaiting()));
