# Contract test baseline on `new_bk_dev`

Baseline for the Rust HTTP contract matrix (`.github/workflows/rust-api-contract-rust.yml`),
recorded from the full-matrix run
[52414954416](https://github.com/The-AI-Republic/pi-dash/actions/runs/52414954416)
at commit `b629e80856ac95bbc336014698eac9ef5e0a679c` on 2026-12-28.
All 36 suites listed in `rust-api/contract-tests/HTTP_SUITES.txt` are green
(0 failed; 5670 passed, 12 skipped, 2 xfailed);
`rust-api/contract-tests/KNOWN_RUST_FAILURES.md` has no entries.

Later `new_bk_dev` changes for I-01 (UOP-01 runner, UOP-06 affected-suite workflow)
and this baseline file are tooling/documentation only and do not change Rust runtime
behaviour, so this run remains the green starting list. Suites outside `HTTP_SUITES.txt`
(`dispatch`, `integrations`, `tasks_*`) run in their own non-HTTP workflows and are not
part of this HTTP matrix baseline.

| Suite                        |   Passed | Skipped | Xfailed | Pytest summary                                        |
| ---------------------------- | -------: | ------: | ------: | ----------------------------------------------------- |
| `api_assets_stickies_intake` |      259 |       0 |       0 | 259 passed in 15.41s                                  |
| `app_analytics`              |       95 |       0 |       0 | 95 passed in 3.89s                                    |
| `app_assets`                 |      241 |       0 |       0 | 241 passed in 127.70s (0:02:07)                       |
| `app_cycles`                 |      180 |       0 |       0 | 180 passed in 26.90s                                  |
| `app_intake`                 |      363 |       0 |       0 | 363 passed in 317.92s (0:05:17)                       |
| `app_integrations`           |      146 |       5 |       0 | 146 passed, 5 skipped in 60.15s (0:01:00)             |
| `app_issues`                 |      339 |       0 |       0 | 339 passed in 55.72s                                  |
| `app_modules`                |      118 |       0 |       0 | 118 passed in 14.31s                                  |
| `app_notifications`          |      103 |       0 |       0 | 103 passed in 10.19s                                  |
| `app_pages`                  |      226 |       0 |       0 | 226 passed in 426.33s (0:07:06)                       |
| `app_project`                |      226 |       0 |       0 | 226 passed in 50.81s                                  |
| `app_scheduler`              |      144 |       0 |       0 | 144 passed in 99.41s (0:01:39)                        |
| `app_views_search`           |      110 |       0 |       0 | 110 passed in 21.73s                                  |
| `app_workspace`              |      437 |       0 |       0 | 437 passed in 333.74s (0:05:33)                       |
| `assistant`                  |       89 |       0 |       0 | 89 passed in 131.99s (0:02:11)                        |
| `auth_device`                |       20 |       0 |       0 | 20 passed in 5.61s                                    |
| `auth_magic`                 |      112 |       0 |       0 | 112 passed in 37.69s                                  |
| `auth_oauth`                 |      104 |       2 |       0 | 104 passed, 2 skipped in 71.14s (0:01:11)             |
| `auth_session`               |      186 |       3 |       0 | 186 passed, 3 skipped, 22 warnings in 58.85s          |
| `body_limit`                 |       14 |       0 |       0 | 14 passed in 1.30s                                    |
| `foundation`                 |       14 |       0 |       0 | 14 passed in 0.42s                                    |
| `license`                    |      366 |       0 |       0 | 366 passed in 245.32s (0:04:05)                       |
| `loop`                       |       85 |       0 |       0 | 85 passed in 99.95s (0:01:39)                         |
| `orchestration`              |       59 |       0 |       0 | 59 passed in 17.70s                                   |
| `prompting`                  |      110 |       0 |       0 | 110 passed in 20.44s                                  |
| `runner`                     |      503 |       1 |       2 | 503 passed, 1 skipped, 2 xfailed in 770.64s (0:12:50) |
| `runner_dedicated`           |       19 |       0 |       0 | 19 passed in 5.87s                                    |
| `runner_models`              |       19 |       0 |       0 | 19 passed in 9.33s                                    |
| `space`                      |      111 |       1 |       0 | 111 passed, 1 skipped in 105.36s (0:01:45)            |
| `v1_cli_auth`                |       95 |       0 |       0 | 95 passed in 12.65s                                   |
| `v1_cycles_modules`          |      192 |       0 |       0 | 192 passed in 54.08s                                  |
| `v1_openapi`                 |       56 |       0 |       0 | 56 passed in 141.11s (0:02:21)                        |
| `v1_projects`                |      244 |       0 |       0 | 244 passed in 13.87s                                  |
| `v1_schedulers`              |       53 |       0 |       0 | 53 passed in 2.75s                                    |
| `v1_work_items`              |      218 |       0 |       0 | 218 passed in 63.51s (0:01:03)                        |
| `web_edge`                   |       14 |       0 |       0 | 14 passed in 1.73s                                    |
| **Total**                    | **5670** |  **12** |   **2** | 36 suites, 0 failed                                   |
