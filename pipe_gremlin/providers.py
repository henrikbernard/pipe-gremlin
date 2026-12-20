"""Small, request-scoped adapters for the pipeline architect."""

import http.client
import json
import re

from .config import Settings

MODELS = {
    "openai": "gpt-5-mini",
    "gemini": "gemini-3.8-flash",
    "anthropic": "claude-sonnet-5-5",
}


def provider_status(settings: Settings) -> dict:
    return {name: {"configured": bool(getattr(settings, name + "_api_key")), "model": model}
            for name, model in MODELS.items()}


def generate(settings: Settings, provider: str, model: str, api_key: str, system: str, prompt: str) -> str:
    if provider not in MODELS:
        raise ValueError("Unknown agent provider.")
    model = str(model or "").strip() or MODELS[provider]
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,99}", model) or ".." in model:
        raise ValueError("Invalid model name.")
    key = str(api_key or "").strip() or str(getattr(settings, provider + "_api_key") or "").strip()
    if not key or not key.isascii() or not key.isprintable():
        raise ValueError(f"Enter a valid {provider} API key or set the server environment variable.")

    headers = {"Content-Type": "application/json"}
    user = {"role": "user", "content": prompt}
    if provider == "openai":
        host, path = "api.openai.com", "/v1/chat/completions"
        headers["Authorization"] = f"Bearer {key}"
        payload = {"model": model, "messages": [{"role": "system", "content": system}, user]}
    elif provider == "gemini":
        host, path = "generativelanguage.googleapis.com", f"/v1beta/models/{model}:generateContent"
        headers["x-goog-api-key"] = key
        payload = {"system_instruction": {"parts": [{"text": system}]},
                   "contents": [{"role": "user", "parts": [{"text": prompt}]}]}
    else:
        host, path = "api.anthropic.com", "/v1/messages"
        headers.update({"x-api-key": key, "anthropic-version": "2023-06-01"})
        payload = {"model": model, "system": system, "messages": [user], "max_tokens": 4096}

    conn = http.client.HTTPSConnection(host, timeout=60)
    try:
        conn.request("POST", path, body=json.dumps(payload), headers=headers)
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(f"{provider} returned HTTP {response.status}. Check the key, model and quota.")
        data = json.loads(response.read(2_000_000))
        if provider == "openai":
            result = data["choices"][0]["message"]["content"]
        elif provider == "gemini":
            result = "".join(p.get("text", "") for p in data["candidates"][0]["content"]["parts"] if not p.get("thought"))
        else:
            result = "".join(p["text"] for p in data["content"] if p["type"] == "text")
        if not isinstance(result, str) or not result.strip() or key in result:
            raise ValueError(f"No usable answer from {provider}.")
        return result.strip()
    except (OSError, http.client.HTTPException, json.JSONDecodeError, UnicodeError, KeyError, IndexError, AttributeError, TypeError):
        raise ValueError(f"Could not get a valid response from {provider}. Check the model and connectivity.") from None
    finally:
        conn.close()
