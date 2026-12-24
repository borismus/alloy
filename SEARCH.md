# Web Search Setup

Alloy's built-in `web_search` tool uses [Serper](https://serper.dev/) to query
Google Search. This is separate from sidebar vault search, which needs no API key
and runs locally through `GET /api/search`.

## Configure Serper

1. Create a Serper account and API key at <https://serper.dev/>.
2. Add the key at the top level of your vault's `config.yaml`:

```yaml
version: 2

# providers: ...

serperApiKey: your-serper-key
```

The key remains in the vault and is sent only to Serper when a model calls
`web_search`.

## Alternative: Keenable

If you'd rather not use Serper, `web_search` can call
[Keenable](https://docs.keenable.ai) instead. Add a Keenable key and leave
`serperApiKey` unset:

```yaml
keenableApiKey: your-keenable-key
```

Serper is still used whenever `serperApiKey` is present. Results come back in
the same shape, and `recency` is sent to Keenable as a `published_after` date.
A Keenable key includes 100,000 free requests a month, with no card needed to
start ([credits](https://docs.keenable.ai/credits)).

## Verify

Ask a tool-capable model to search the web, or invoke a skill that calls
`web_search`. A successful call appears as a search pill in the response.

Claude and Codex subscription adapters may also invoke native web tools supplied
by their CLIs. Those searches do not use `serperApiKey`; Alloy still surfaces
them as tool pills.

## Troubleshooting

- **`SERPER_API_KEY not configured`** — add `serperApiKey` (or
  `keenableApiKey`) exactly as shown above. It applies from the next turn.
- **401/403 from Serper** — verify the key and account status.
- **No search pill** — explicit `/skill-name` invocation is deterministic;
  autonomous tool selection remains model-dependent.

SearXNG configuration is not currently supported by the Rust backend.
