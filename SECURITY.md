# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in Pipe Gremlin, please open a private security advisory on GitHub rather than filing a public issue.

## Operational Security Notes

- **Local-first binding:** By default, Pipe Gremlin binds to `127.0.0.1:8765`. Do not expose the server directly to untrusted networks without authentication and reverse-proxy TLS termination.
- **Other websites:** The server rejects changes sent by other web origins and, when bound to loopback, requests under any other hostname. Behind a reverse proxy, list the public origin, such as `https://pipes.example.com`, in `PIPE_GREMLIN_ALLOWED_ORIGINS` (comma-separated). `/api/webhooks/<id>` accepts any origin.
- **Python transform execution:** Python transforms execute user-authored Python code in a child subprocess with a configurable timeout (`PIPE_GREMLIN_PY_TIMEOUT`). Treat Python node code with the same trust boundary as local scripts.
- **Provider keys** can be supplied per draft or through `OPENAI_API_KEY`, `GEMINI_API_KEY` and `ANTHROPIC_API_KEY`. Server keys are available for requests from users with edit permission. The editor clears the key on submission. Prompts and proposed SQL are saved and visible to workspace readers. Keep credentials and sensitive values out of both.
- **ClickHouse passwords** are cached in server memory after successful discovery for a matching workspace, host, port, user and database across environments. They are absent from exported designs. Restrict access to the source account and restart the server to clear the cache.
- **Shared access** uses simulated roles from request headers. Only allow trusted users. A development run can access local files and write to configured external destinations. Review generated SQL, Python and export settings before running.
