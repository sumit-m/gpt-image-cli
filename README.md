# gpt-image (gpt-image-cli)

OpenAI images from the terminal on a ChatGPT plan (Plus or Pro), with no API key. It calls the
image endpoints Codex uses for its built-in image tool, signed in with your ChatGPT account. The
commands, flags, `.json` sidecars and `--json` output match imagine (grok-imagine-cli) and mage,
so the same agent can drive any of them.

**Caveat:** these endpoints are Codex's, not a documented API. OpenAI can change or block them,
and scripted use of a subscription is a grey area of its terms. `gpt-image doctor --live` checks
the behaviour this tool depends on.

## Setup

1. Keep `gpt-image`, `models.ini` and `presets.ini` in one folder; the tool is portable.
2. Sign in once: `gpt-image login` prints a code to enter at `https://auth.openai.com/codex/device`
   (works the same on a server). The sign-in is saved in `config.ini` next to the binary. Keep
   that file private. It is a sign-in of its own: a Codex CLI signed in to the same account keeps
   its own, and neither signs the other out. After a new or renewed plan, sign in again.

Build: `cargo build --release`, then copy `target/release/gpt-image` next to the ini files.

## Commands

| Command | Aliases | Purpose |
|---|---|---|
| `gpt-image generate <prompt> [--image <path\|url> …] [opts]` | `gen` | Generate images; with `--image`, edit or combine those (up to 5). Name them `<IMAGE_0>`, `<IMAGE_1>`… in the prompt |
| `gpt-image models [--json]` | | The models in `models.ini`, with aspects and sizes |
| `gpt-image quota [--json] [--count <n> --ref-count <n>]` | | The plan's image limit (as last seen) and Codex's limits; with `--count`, a cost estimate |
| `gpt-image doctor [--offline] [--live] [--json]` | | Check files, sign-in and access; `--live` makes one square image and checks its size |
| `gpt-image login [--no-browser]` | | Device-code sign-in (never opens a browser) |
| `gpt-image logout` | | Forget the sign-in |
| `gpt-image whoami [--json]` | `account` | The signed-in account, plan and token expiry |
| `gpt-image version` | `-v`, `--version` | Print the version |

```sh
gpt-image generate "a red fox in snow" --aspect 16:9 --output out/
gpt-image gen --background transparent --aspect 1:1 "a fox sticker" --output out/
gpt-image gen --image a.png --image b.png "the fox from <IMAGE_0> in the style of <IMAGE_1>" --output out/
gpt-image gen --count 3 "a lighthouse in a storm" --output out/
```

## Options

| Flag | Default | Values |
|---|---|---|
| `--prompt "<text>"` | the loose words | any text |
| `--model <m>` | `gpt-image-2` | an id or display name from `models.ini` (the backend picks the model itself) |
| `--aspect <a>` | `1:1` (`aspect_default`); with `--image`, the first image's nearest; `auto`: the backend picks | `2:3`, `3:2`, `4:3`, `3:4`, `1:1`, `9:16`, `16:9`, `auto` |
| `--background <b>` | `opaque` | `opaque`, `transparent` (an RGBA PNG) |
| `--count <n>` | 1 | 1–10, one request each, each saved as it lands |
| `--image <path\|url>` | | repeat, up to 5: PNG, JPEG, WebP or GIF, 25 MB each |
| `--output <path>` | the current folder | a folder gets each image (a random UUID name) plus a `.json` sidecar; a file path keeps its name (`_<n>` when several) |
| `--preset <name>` | | a section of `presets.ini` |
| `--verbose`, `--timeout <s>`, `--proxy <url>`, `--base-url <url>` | | log requests; HTTP timeout (300); proxy; endpoint base (must be on chatgpt.com) |

No `--res`, `--quality` or output format: the backend ignores them (it picks its own quality,
recorded in the sidecar, and always returns PNG). The size comes from a sentence added to the
prompt sent ("Generate the image with a width of W pixels and a height of H pixels (A:B aspect
ratio)."), measured exact at the sizes in `models.ini`; the sidecar's `prompt` is yours, without
it. Sizes aren't promised: the sidecar records the file's real size, and a mismatch is warned on
stderr.

Output:

```
model: gpt-image-2, 16:9, 1672x941, medium, 25s
cost: $0.02 (estimate)
saved: /home/me/out/0f3c….png
```

`cost` is an estimate: the response's token counts at OpenAI's gpt-image-2 list prices (what the
Image API would bill), not a charge; the plan has limits instead (`quota`).

With `--json`, `generate` prints one object instead: `{"items": [{"path", "sidecar"}], "cost":
<usd>}`; the sidecar holds everything else. Errors print `Error: <message>` and `  → <hint>` on
stderr, or with `--json` `{"error": {"code", "message", "hint", …}}`, without account or request
ids. Exit codes: 1 general, 2 usage, 3 sign-in or plan, 4 rate limit or quota, 5 timeout,
6 network, 10 blocked by moderation. If a later image of `--count` fails, the ones made are still
reported (a warning on stderr, exit 0).

## Files (next to the binary)

- **`models.ini`**: one section per model id: `architecture`, `display`, `media`, `aspects`,
  `aspect_default`, `resolutions`, `res_default`, `aspect_size_<res>` (the size per aspect),
  `backgrounds`, `background_default`, `speed`, `max_refs`. Change a size here if the backend
  changes; no rebuild.
- **`presets.ini`**: `--preset` settings: `model_id`, `aspect_ratio`, `background`, `prompt`.
- **`config.ini`**: `[login]` (written by `login`, refreshed under `config.ini.lock`), `[limits]`
  (the last image limit seen), and optional `[settings]`: `base-url`, `timeout`, `proxy`, `model`.
  Environment: `GPT_IMAGE_BASE_URL`, `GPT_IMAGE_TIMEOUT`, `GPT_IMAGE_VERBOSE`, `HTTPS_PROXY`.

## Sidecar

`name`, `prompt`, `architecture` (`openai`), `model_id`, `aspect_ratio`, `resolution`, `width`,
`height`, `type` (`generate` or `edit`), `duration_sec`, `status`, `created_at`, `quality` (the
backend's), `background`, `output_tokens`, and `sources` for edits.

## Credits

See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
