"""Refresh the docs home's booking results with examples/room-booking/.venv/bin/python."""
import json
import os
import sys
from pathlib import Path
from uuid import uuid4

from fastapi.testclient import TestClient

docs = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(docs.parent / "examples/room-booking"))
from app import app  # noqa: E402


def capture():
    os.environ.pop("ROOM_BOOKING_MODEL", None)
    member = {"Authorization": "Bearer demo-member"}
    approver = {"Authorization": "Bearer demo-approver"}
    slot = {"room": "부들", "day": "2027-04-14", "hour": 10}
    result = {}
    for approved in (True, False):
        # Start a fresh runtime so both branches use the same available slot.
        with TestClient(app) as client:
            thread = str(uuid4())
            path = f"/requests/{thread}"
            response = client.post(path, json=slot, headers=member)
            response.raise_for_status()
            events = [json.loads(line[5:]) for line in response.text.splitlines() if line.startswith("data:")]
            started = next(e for e in events if e["type"] == "RUN_STARTED")
            finished = next(e for e in events if e["type"] == "RUN_FINISHED")
            before = client.get(path, headers=member).json()
            [question] = before["snapshot"]["pendingQuestions"]
            calls = [e for e in events if e["type"] == "TOOL_CALL_START"]
            assert started["runId"] == finished["runId"] == question["runId"]
            assert calls[-1]["toolCallId"] == question["toolCallId"]
            result["request"] = {
                "message": before["snapshot"]["messages"][0]["content"],
                "startEvent": started["type"],
                "agent": question["agent"],
                "modelCalls": [e["toolCallName"] for e in calls],
                "offeredTools": [sorted(r.tool_names) for r in app.state.scripted.requests_for(thread)],
                "finishEvent": finished["type"],
                "wireOutcome": finished["outcome"]["type"],
                "reason": finished["outcome"]["interrupts"][0]["reason"],
                "confirmed": before["confirmed"],
            }
            decision = {"question_id": question["id"], "approved": approved}
            denied = client.post(path + "/decision", json=decision, headers=member)
            answer = client.post(path + "/decision", json=decision, headers=approver)
            answer.raise_for_status()
            after = client.get(path, headers=member).json()
            tool_result = next(m for m in after["snapshot"]["messages"]
                               if m.get("toolCallId") == question["toolCallId"] and m["role"] == "tool")
            assert denied.status_code == 403 and after["snapshot"]["threadId"] == started["threadId"]
            assert answer.json()["run_id"] != started["runId"] and not after["snapshot"]["pendingQuestions"]
            assert after["confirmed"] == approved
            result["approved" if approved else "rejected"] = {
                "unauthorizedStatus": denied.status_code, "outcome": answer.json()["outcome"],
                "confirmed": after["confirmed"], "toolResult": tool_result["content"],
            }
    return result


if __name__ == "__main__":
    output = docs / "src/landing/room-trace.json"
    output.write_text(json.dumps(capture(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
