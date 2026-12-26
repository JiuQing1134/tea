"""Tiny OpenAI-compatible proxy in front of llama-server for the weak-model A/B.
The 1.5B/3B Qwen2.5-Coder GGUF emits tool calls as ```json {"name":..,"arguments":..}``` text
instead of <tool_call> tags; this proxy turns such a block into a real OpenAI tool_call so the
weak model can drive tools. Both A/B arms go through the same proxy (format repair only)."""
import json, re, sys, uuid, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

UPSTREAM = "http://127.0.0.1:11434/v1/chat/completions"
LOG = r"C:\Users\九卿\AppData\Local\Temp\toolfix_proxy.log"

def log(msg):
    try:
        with open(LOG, "a", encoding="utf-8") as f: f.write(msg + "\n")
    except Exception: pass

def extract_tool_calls(content):
    """Return (list_of_calls, remaining_text). Handles 1+ JSON objects, fenced or raw."""
    if not content: return [], content
    dec = json.JSONDecoder()
    calls, spans = [], []
    for m in re.finditer(r"```(?:json)?\s*(.*?)\s*```", content, re.S):
        inner = m.group(1)
        i = 0
        while i < len(inner):
            while i < len(inner) and inner[i] not in "{[":
                i += 1
            if i >= len(inner): break
            try:
                obj, j = dec.raw_decode(inner, i)
            except Exception:
                i += 1; continue
            if isinstance(obj, dict) and isinstance(obj.get("name"), str) and ("arguments" in obj or "parameters" in obj):
                calls.append(obj); spans.append((m.start(), m.end()))
            i = j
    if not calls:
        i = 0
        while i < len(content):
            if content[i] == "{":
                try:
                    obj, j = dec.raw_decode(content, i)
                except Exception:
                    i += 1; continue
                if isinstance(obj, dict) and isinstance(obj.get("name"), str) and ("arguments" in obj or "parameters" in obj):
                    calls.append(obj); spans.append((i, j))
                i = j
            else:
                i += 1
    out = []
    for obj in calls:
        args = obj.get("arguments", obj.get("parameters"))
        if isinstance(args, str):
            try: args = json.loads(args)
            except Exception: args = {"input": args}
        if not isinstance(args, dict): args = {"input": args}
        out.append({"name": obj["name"], "arguments": args})
    if not out: return [], content
    rest = content
    for st, en in sorted(set(spans), reverse=True):
        rest = rest[:st] + " " + rest[en:]
    rest = re.sub(r"</?tool_response>.*?(</tool_response>|$)", "", rest, flags=re.S).strip()
    return out, rest

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def _send(self, code, body, ctype="application/json"):
        data = body if isinstance(body, bytes) else body.encode("utf-8")
        self.send_response(code); self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data))); self.end_headers(); self.wfile.write(data)
    def do_POST(self):
        if not self.path.rstrip("/").endswith("/chat/completions"):
            return self._send(404, json.dumps({"error": "not found"}))
        n = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(n) or b"{}")
        want_stream = bool(body.get("stream"))
        body["stream"] = False
        body.pop("stream_options", None)
        body.setdefault("max_tokens", 256)
        req = urllib.request.Request(UPSTREAM, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=600) as r:
                resp = json.loads(r.read())
        except Exception as e:
            return self._send(500, json.dumps({"error": {"message": f"upstream: {e}"}}))
        msg = resp.get("choices", [{}])[0].get("message", {})
        content = msg.get("content") or ""
        calls = msg.get("tool_calls") or []
        if not calls:
            tcs, rest = extract_tool_calls(content)
            if tcs:
                calls = [{"id": "call_" + uuid.uuid4().hex[:20], "type": "function",
                          "function": {"name": tc["name"], "arguments": json.dumps(tc["arguments"])}} for tc in tcs]
                content = rest
                log("rewrote tool call(s): " + "; ".join(f"{tc['name']} {json.dumps(tc['arguments'])[:80]}" for tc in tcs))
            elif content.strip():
                log(f"text reply ({len(content)} chars): {content.strip()[:120]!r}")
        finish = "tool_calls" if calls else (resp.get("choices", [{}])[0].get("finish_reason") or "stop")
        usage = resp.get("usage") or {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}
        model = body.get("model", "weak")
        if not want_stream:
            out = {"id": "chatcmpl-proxy", "object": "chat.completion", "model": model,
                   "choices": [{"index": 0, "message": {"role": "assistant", "content": content or None, **({"tool_calls": calls} if calls else {})}, "finish_reason": finish}],
                   "usage": usage}
            return self._send(200, json.dumps(out))
        chunks = []
        delta = {"role": "assistant", "content": content if content else (None if calls else "")}
        if calls:
            tcs = []
            for i, c in enumerate(calls):
                tcs.append({"index": i, "id": c["id"], "type": "function",
                            "function": {"name": c["function"]["name"], "arguments": c["function"]["arguments"]}})
            delta["tool_calls"] = tcs
        chunks.append({"id": "chatcmpl-proxy", "object": "chat.completion.chunk", "model": model,
                       "choices": [{"index": 0, "delta": delta, "finish_reason": None}]})
        chunks.append({"id": "chatcmpl-proxy", "object": "chat.completion.chunk", "model": model,
                       "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]})
        chunks.append({"id": "chatcmpl-proxy", "object": "chat.completion.chunk", "model": model,
                       "choices": [], "usage": {"prompt_tokens": usage.get("prompt_tokens", 0),
                                                "completion_tokens": usage.get("completion_tokens", 0),
                                                "total_tokens": usage.get("total_tokens", 0),
                                                "prompt_cache_hit_tokens": (usage.get("prompt_tokens_details") or {}).get("cached_tokens", 0)}})
        sse = "".join("data: " + json.dumps(c) + "\n\n" for c in chunks) + "data: [DONE]\n\n"
        self._send(200, sse, "text/event-stream")

if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 11435
    log("=== proxy start ===")
    ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
