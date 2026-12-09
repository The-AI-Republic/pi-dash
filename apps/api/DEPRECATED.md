# DEPRECATED: `apps/api` — legacy Python/Django backend

> **DEPRECATED (2026-12-07):** the Python/Django backend (`apps/api`) is deprecated and frozen. The active backend is `rust-api/`. Do not change or build on this folder — make the change in `rust-api/` instead.

`apps/api` was the Pi Dash backend: a Django + Django REST Framework application serving the API.

It was deprecated on 2026-12-07, when epic NEWPIDASH-375 finished: the active system (`rust-api/`, `apps/web_new/`, `apps/live/`) no longer depends on it.

It stays in the repo only as a reference and comparison oracle until a later deletion epic removes it. Do not fix, extend, or build on it — build in `rust-api/` instead.
