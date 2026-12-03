"""Rebuild the hero film, still and label coordinates with Chrome, Playwright and ffmpeg."""
import base64
import json
import subprocess
import tempfile
import threading
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from playwright.sync_api import sync_playwright

DOCS = Path(__file__).resolve().parents[1]
ASSETS = DOCS / "src/landing"
FPS = 30
WIDTH, HEIGHT = 1800, 1080


class QuietHandler(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def capture(folder):
    handler = partial(QuietHandler, directory=str(DOCS))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server, sync_playwright() as pw:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        browser = pw.chromium.launch(channel="chrome", args=["--enable-unsafe-swiftshader"])
        try:
            page = browser.new_page()
            page.route("**/__render-instrument", lambda route: route.fulfill(
                content_type="text/html", body='''<script type="importmap">{"imports":{
                  "three":"/node_modules/three/build/three.module.js",
                  "three/addons/":"/node_modules/three/examples/jsm/"}}</script><canvas></canvas>'''))
            page.goto(f"http://127.0.0.1:{server.server_port}/__render-instrument")
            duration, still = page.evaluate("""async ([width,height])=>{
                const {createInstrument}=await import('/src/landing/runtime-instrument.js');
                const {period,stillTime}=await import('/src/landing/instrument-story.js');
                const view=document.querySelector('canvas'), scene=createInstrument(view);
                scene.resize(width,height);
                const image=document.createElement('canvas'); image.width=width;image.height=height;
                const ctx=image.getContext('2d');
                const bg=ctx.createRadialGradient(width*.52,height*.48,5,width*.52,height*.48,width*.57);
                bg.addColorStop(0,'#2c443a'); bg.addColorStop(.7,'#172821'); bg.addColorStop(1,'#101c19');
                window.frame=time=>{
                    const {x,y}=scene.render(time);
                    ctx.fillStyle=bg;ctx.fillRect(0,0,width,height);ctx.drawImage(view,0,0);
                    return [image.toDataURL('image/jpeg',.94).split(',')[1],
                      [Math.round(x*1000/width),Math.round(y*1000/height)]];
                };
                window.poster=()=>{
                    const poster=document.createElement('canvas');
                    poster.width=1200;poster.height=720;
                    poster.getContext('2d').drawImage(image,0,0,1200,720);
                    return poster.toDataURL('image/webp',.88).split(',')[1];
                };
                return [period,stillTime];
            }""", [WIDTH, HEIGHT])
            pins = []
            for index in range(round(duration * FPS)):
                image, pin = page.evaluate("t=>window.frame(t)", index / FPS)
                (folder / f"frame-{index:03}.jpg").write_bytes(base64.b64decode(image))
                pins.append(pin)
                if index == round(still * FPS):
                    (folder / "poster.webp").write_bytes(base64.b64decode(page.evaluate("window.poster()")))
        finally:
            browser.close()
            server.shutdown()
    return pins


def main():
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        pins = capture(folder)
        ffmpeg = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y"]
        subprocess.run(ffmpeg + ["-framerate", str(FPS), "-i", "frame-%03d.jpg", "-vf",
            "scale=1200:720:flags=lanczos", "-c:v", "libx264", "-crf", "23", "-preset", "slow",
            "-pix_fmt", "yuv420p", "-g", str(FPS), "-movflags", "+faststart", "-an", "scene.mp4"],
            cwd=folder, check=True)
        (ASSETS / "runtime-cutaway.mp4").write_bytes((folder / "scene.mp4").read_bytes())
        (ASSETS / "runtime-cutaway.webp").write_bytes((folder / "poster.webp").read_bytes())
        (ASSETS / "runtime-pins.json").write_text(json.dumps(pins, separators=(",", ":")) + "\n")


if __name__ == "__main__":
    main()
