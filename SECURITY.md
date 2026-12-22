# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in Pipe Gremlin, please open a private security advisory on GitHub rather than filing a public issue.

## Operational Security Notes

- **Local-first binding:** By default, Pipe Gremlin binds to `127.0.0.1:8765`. Do not expose the server directly to untrusted networks without authentication and reverse-proxy TLS termination.
- **Other websites:** The server rejects changes sent by other web origins and, when bound to loopback, requests under any other hostname. Behind a reverse proxy, list the public origin, such as `https://pipes.example.com`, in `PIPE_GREMLIN_ALLOWED_ORIGINS` (comma-separated). `/api/webhooks/<id>` accepts any origin.
- **Python transform execution:** Python Refinery nodes execute user-authored Python code in a child subprocess with a configurable timeout (`PIPE_GREMLIN_PY_TIMEOUT`). Treat Python node code with the same trust boundary as local scripts.
- **API keys:** Optional LLM integration reads `OPENAI_API_KEY` or `GEMINI_API_KEY` strictly from environment variables and never stores credentials in workspace files or database snapshots.
