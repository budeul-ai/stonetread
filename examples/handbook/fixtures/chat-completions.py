"""Serve a fixed Chat Completions stream for the ModelProvider handbook example."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class ChatCompletions(BaseHTTPRequestHandler):
    def do_POST(self) -> None:
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        if self.headers.get("Authorization") != "Bearer handbook-demo":
            self.send_error(401, "Use the handbook-demo API key")
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= 1_048_576:
                self.send_error(413)
                return
            request = json.loads(self.rfile.read(length))
        except (ValueError, UnicodeDecodeError):
            self.send_error(400, "Expected a JSON request")
            return
        if (
            not isinstance(request, dict)
            or request.get("model") != "minutes-v1"
            or request.get("stream") is not True
        ):
            self.send_error(400, "Expected streaming with model minutes-v1")
            return

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.end_headers()
        for text, finish in [("결정: ", None), ("금요일 배포", "stop")]:
            chunk = {"choices": [{"index": 0, "delta": {"content": text}, "finish_reason": finish}]}
            event = json.dumps(chunk, ensure_ascii=False)
            self.wfile.write(f"data: {event}\n\n".encode())
            self.wfile.flush()
        self.wfile.write(b"data: [DONE]\n\n")


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 18080), ChatCompletions) as server:
        print("예제 모델 서버가 http://127.0.0.1:18080/v1 에서 대기합니다.", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
