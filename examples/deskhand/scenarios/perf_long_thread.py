"""Times what a long thread costs through the HTTP endpoints (S21). Prints one line per measure.

python3 -I perf_long_thread.py BASE THREAD_PREFIX
"""
import json, sys, time, urllib.request, concurrent.futures as cf

BASE, PREFIX = sys.argv[1], sys.argv[2]

def post(path, body, user="pat", stream=True):
    req = urllib.request.Request(BASE + path, data=json.dumps(body).encode(), method="POST",
                                 headers={"content-type": "application/json", "x-user": user})
    t0 = time.time()
    with urllib.request.urlopen(req, timeout=300) as r:
        data = r.read()  # the SSE stream until the thread is idle
    return time.time() - t0, data

def get(path, user="pat"):
    req = urllib.request.Request(BASE + path, headers={"x-user": user})
    t0 = time.time()
    with urllib.request.urlopen(req, timeout=300) as r:
        data = r.read()
    return time.time() - t0, data

def body(thread, messages):
    return {"threadId": thread, "runId": "r", "state": {}, "tools": [], "context": [], "forwardedProps": {}, "messages": messages}

def user_msg(i, text):
    return {"id": f"{PREFIX}-m{i}", "role": "user", "content": text}

# 1. A thread with 100 finished runs (one short scripted answer each).
T = f"{PREFIX}-long"
t0 = time.time()
times = []
for i in range(100):
    dt, _ = post(f"/threads/{T}/runs?after=1000000", body(T, [user_msg(i, f"note {i}: order A-100{i % 4} is fine")]))
    times.append(dt)
print(f"100 runs one after another: {time.time() - t0:.1f}s in all; one request: median {sorted(times)[50]*1000:.0f} ms, slowest {max(times)*1000:.0f} ms")

# 2. The standard client sends the whole list each time: the snapshot's messages back, plus one new one.
dt, snap = get(f"/threads/{T}")
history = json.loads(snap)["messages"]
print(f"snapshot of the thread: {len(history)} messages, {len(snap)} bytes, {dt*1000:.0f} ms")
msgs = [{k: m[k] for k in ("id", "role", "content") if k in m} for m in history] + [user_msg(1000, "one more question")]
dt, data = post(f"/threads/{T}/runs?after=1000000", body(T, msgs))
print(f"POST /runs with a history of {len(msgs)} messages ({len(json.dumps(body(T, msgs)))} bytes): {dt*1000:.0f} ms to the end of the stream")
req = urllib.request.Request(BASE + f"/threads/{T}/messages", data=json.dumps(body(T, msgs[:-1] + [user_msg(1001, 'and another')])).encode(), method="POST",
                             headers={"content-type": "application/json", "x-user": "pat"})
t0 = time.time(); urllib.request.urlopen(req, timeout=300).read(); dt = time.time() - t0
print(f"POST /messages with the same history: {dt*1000:.0f} ms to the 202")
time.sleep(2)

# 3. Stop on a thread with ~100 finished runs.
t0 = time.time()
urllib.request.urlopen(urllib.request.Request(BASE + f"/threads/{T}/stop", data=b"", method="POST", headers={"x-user": "pat"}), timeout=300).read()
print(f"cancel_thread on a thread with ~102 finished runs: {(time.time() - t0)*1000:.0f} ms")

# 4. 30 threads at once.
def one(i):
    t = f"{PREFIX}-c{i}"
    return post(f"/threads/{t}/runs", body(t, [user_msg(2000 + i, f"hello from thread {i}")]), user=f"u{i}")[0]
t0 = time.time()
with cf.ThreadPoolExecutor(30) as ex:
    ds = list(ex.map(one, range(30)))
print(f"30 threads at once: all done in {time.time() - t0:.1f}s; one request: median {sorted(ds)[15]*1000:.0f} ms, slowest {max(ds)*1000:.0f} ms")

# 5. The long thread's events from the start (a screen that joins with after=0).
dt, data = get(f"/threads/{T}/events?after=0")
print(f"GET /events?after=0 on the long thread: {data.count(b'data:')} events, {len(data)} bytes, {dt*1000:.0f} ms")
