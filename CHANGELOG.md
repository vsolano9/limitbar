# Changelog

## 2.5.1 - 2026-12-01

- **Antigravity Gemini quotas restored**: the server stopped including the `Gemini Models` group (Gemini weekly `wk` and 5-hour `5h`) in `v1internal:retrieveUserQuotaSummary` for the `antigravity/<version>` user agent, so `AG` lost its weekly bar and the 5-hour bar fell back to `fetchAvailableModels`. Limitbar now identifies with the CLI's `antigravity/cli/<version>` form, as `agy` 1.5.20 does, and gets both Gemini pools from the summary again (one request per check).

## 2.5.0 - 2026-11-30

- **Antigravity weekly and 5-hour quotas**: `AG` now draws the Gemini weekly pool (`wk`, window key `weekly`) above the Gemini 5-hour pool, whose tag changes from `gem` to `5h` (the window key stays `gemini` for scripts that read Limitbar's state). The Claude and GPT-OSS pools show as `3p` (5-hour) and, in the tooltip and `--probe`, `3pw` (weekly, key `partner_weekly`). Default bars are `wk`, `5h` and `3p`; `wk` and `3p` appear only when reported.
  - Readings come from `v1internal:retrieveUserQuotaSummary`, the endpoint `agy /usage` uses. `fetchAvailableModels` is asked only when the summary fails (an HTTP 403 from the summary alone included), leaves out the Gemini 5-hour pool or its reset time, or reports a 5-hour window whose reset has passed. A summary window without a future reset is then replaced by the fallback's window whole, usage and reset together, and otherwise the higher of the two 5-hour readings wins.
  - Each check sends at most two requests in total, across every sign-in it tries; the plan name is looked up on a check with a request to spare. A sign-in and project pair the provider rejects is moved behind untried pairs on later checks (remembered in memory only), so a working sign-in or alternate project behind failing ones is reached over subsequent checks; once all are rejected they all get a fresh try. A pair whose check, fallback included, still has no current Gemini 5-hour window (or no usable reading at all) also goes last next time; a 429 never counts against a pair. The plan name stays with the account it was looked up for (including across a project switch on the same sign-in): after a switch to another account it is left out until that account's own plan request answers. A blank account name counts as none.
  - A `fetchAvailableModels` entry whose reset has already passed is ignored, so a stale model row cannot hide a current one in the same pool.
  - An HTTP 429 from any of these requests backs off the whole source until `Retry-After`, instead of publishing a partial reading as fresh.
- **Docking from another desktop**: when Limitbar is started from a hidden or sandboxed desktop (for example by an agent tool), it now starts again on the desktop that holds the taskbar instead of running invisibly. `--exit` and a second launch find the running widget on any desktop of the session.
- `install.ps1` stops the running copy with the new exe's `--exit` and starts the new one through the signed-in user's Explorer, falling back to a direct start on the default desktop. It waits only for copies in the current Windows session, so another signed-in user's widget no longer blocks an install.
- `--version` and `--help` no longer panic when their output pipe is closed early (for example when PowerShell captures a windowed app's output), matching `--probe`.
- Docs list Antigravity among the built-in providers, the `"auto"` sources and the default labels, and the schema names the Antigravity window keys.

## 2.4.1 - 2026-11-26

- **Antigravity file-storage & T3 Code profiles**: `antigravity` now also reads read-only OAuth tokens from `<dir>\antigravity-cli\antigravity-oauth-token` and `<T3CODE_HOME|~/.t3>\userdata\providers\antigravity\*\antigravity-acp\antigravity-oauth-token` beside Windows Credential Manager (`gemini:antigravity`), picking the freshest non-expired token by `token.expiry` (and its matching `default_project_id.txt`). This keeps `AG` usage fresh when Antigravity runs under T3 Code's file-storage ACP profiles without needing standalone `agy` to refresh Credential Manager.

## 2.4.0 - 2026-11-22

- **Antigravity** (Google's `agy` CLI with a Google AI Pro or Ultra sign-in) is a new built-in provider, `AG`. It draws two 5-hour pools: `gem` for Gemini models and `3p` for the Claude and GPT-OSS models Antigravity also serves, with their reset times, and the tooltip shows the plan (`Google AI Pro`). It reads the sign-in `agy` keeps in Windows Credential Manager (`gemini:antigravity`) without refreshing or writing it; like the other built-ins it shows as idle once that token expires, until `agy` runs again. Signed-in PCs find it automatically; add `{ "provider": "antigravity" }` to an explicit `sources` list.

## 2.3.0 - 2026-11-09

- **Claude's Fable share**: Max and Ultra include Fable models up to half of the weekly limit. Claude sources now draw a `fab` row with the percent of that share used (and its reset) beside `wk`, and the tooltip and `--probe` list it. It appears only where Anthropic reports the share, and the cached state keeps it under the key `fable` for scripts that read Limitbar's state.
- **Codex models with their own limit**: when the Codex usage report marks a model (such as GPT-6 Astra) unavailable, the Codex tooltip and `--probe` say so.

## 2.2.0 - 2026-10-30

- **Claude's new plan names**: Anthropic renamed Max 20x to Ultra and Max 5x to Max on 2026-10-30, so the tooltip and `--probe` now say `Ultra` and `Max` (also for a future `ultra` tier or subscription type).
- **No 5-hour bar where there is no 5-hour limit**: Ultra loses the 5-hour limit, account by account. A Claude source with the default bars now draws only `wk` once its reading has no 5-hour window, and the tooltip leaves it out; accounts that still have the limit keep both bars. Bars you list yourself in `bars` are drawn as configured.
- `install.ps1` starts Limitbar through Explorer, so the widget keeps running after the terminal or agent tool that ran the script closes. Some hosts run scripts in a job object that ends every child process with it.

## 2.1.0 - 2026-10-12

- **This PC's load**: a new `system` provider shows CPU, memory, GPU, disk and network use as Task Manager's Processes tab reports them, sampled every 2 seconds (`poll_seconds`, 1 to 60). It is optional: add `{ "provider": "system" }` to `sources` for a `PC` block with `cpu`, `mem` and `gpu`, or pick up to three metrics per source with `bars`.
  - Tooltips list the busiest processes per metric (`top`, default 3), grouped by name like Task Manager (`chrome (18) 1.4 GB`), plus details: used and total memory, the busiest GPU engine, disk throughput and the busiest disk, the network adapter and its link speed.
  - Only the configured metrics are measured, and system values are never cached. The menu gains **Open Task Manager**. The starter settings file includes a disabled `system` entry.
- Tooltip lines can carry extra details. System load reads "busy"/"idle" (memory "used"/"free") instead of "used"/"left".
- `--probe` measures system sources over one second and prints their process lists. It no longer panics when its output is cut short (`limitbar --probe | Select -First 3`).

## 2.0.0 - 2026-10-09

First open-source release (MIT).

- **Custom providers** without rebuilding:
  - `http`: one request to any JSON endpoint. Bars are mapped by JSON paths: a percentage (with scale), used or remaining against a limit, reset times as ISO 8601, unix seconds or ms, or seconds from now. Plan, account and note fields.
  - Secrets come from `vars`: environment variables, files (with a JSON path), Windows Credential Manager or a command. `${name}` and `${env:NAME}` templates work in the URL, headers and body.
  - Optional sign-in expiry: a timestamp or a JWT `exp`, after which the source shows as idle.
  - `command`: any program that prints Limitbar's provider format. It runs hidden, with a timeout and error reporting.
  - `file`: the same format read from a file another tool writes. The file's age counts as the time of the reading.
- **Any number of sources**, each polled on its own interval (`poll_seconds` per source), in parallel.
- **Settings**:
  - `config.json` accepts comments and trailing commas, has a JSON Schema (`limitbar.schema.json`) and reloads automatically when saved.
  - **Edit settings…** in the menu creates a starter file.
  - Problems are listed in every tooltip and by `--probe` instead of being ignored silently.
  - `"auto"` in `sources` adds every signed-in built-in provider at that position. Explicit entries override it, and `"enabled": false` hides one.
  - Per source: `color` (one colour, or dark and light), `bars` (choose, order and relabel rows, up to three), `page` (menu link), `poll_seconds`, `id`.
  - Appearance: font, size, bar width and height, gap, tags and percentages on or off, used or remaining, warning thresholds, palette colours for dark and light.
  - `position` (`auto`, `left`, `right`) and `theme` (`auto`, `dark`, `light`).
- **Discovery** finds `~\.claude` (or `CLAUDE_CONFIG_DIR`) and every `~\.claude-<name>` login, not only `~\.claude-account<N>`.
- Tooltips show amounts when a provider reports them ("12.5 of 50 USD"). The menu lists one usage page per distinct link.
- A placeholder block explains what to do when nothing is signed in or configured.
- `--version` and `--help`. `--probe` prints the settings file in use and its warnings.
- Internals:
  - each built-in provider is its own module under `src/providers/`;
  - the HTTP client supports `http://`, ports and concurrent requests;
  - the state cache keeps entries of hidden sources.
- The 1.x `kind`, `label`, `name` and `dir` settings and the 1.x cache still load.

## 1.1.0 - 2026-10-09

- Grok (Grok Build CLI) source `GK`:
  - weekly credit usage from `cli-chat-proxy.grok.com/v1/billing`, plan name from `/v1/settings`;
  - idle when the six-hour token has expired.
- Cursor (Cursor Agent CLI) source `CU`:
  - two monthly bars, Cursor models (`cur`) and other models (`api`), plan from `GetPlanInfo`;
  - Cursor's status line in the tooltip.
- Keyed usage windows per source; per-provider usage pages in the menu; `--probe`.

## 1.0.0 - 2026-10-08

- First release: taskbar widget with Claude 5-hour and weekly usage per account and Codex weekly usage, tooltips with reset times, click to refresh, dark/light theme, DPI aware, Explorer-restart recovery, cached values for idle accounts, installer.
