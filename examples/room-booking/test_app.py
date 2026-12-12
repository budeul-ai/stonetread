from uuid import uuid4

from fastapi.testclient import TestClient

from app import app

MEMBER = {"Authorization": "Bearer demo-member"}
APPROVER = {"Authorization": "Bearer demo-approver"}
SLOT = {"room": "부들", "day": "2027-04-14", "hour": 10}


def test_only_approved_request_books_a_slot_and_retries_are_safe(monkeypatch):
    monkeypatch.delenv("ROOM_BOOKING_MODEL", raising=False)
    with TestClient(app) as client:
        def submit():
            path = f"/requests/{uuid4()}"
            response = client.post(path, json=SLOT, headers=MEMBER)
            assert response.status_code == 200
            assert response.headers["content-type"].startswith("text/event-stream")
            assert "RUN_FINISHED" in response.text
            item = client.get(path, headers=MEMBER).json()
            assert not item["confirmed"]
            first, second = app.state.scripted.requests_for(path.split("/")[-1])
            assert "reserve_room" not in first.tool_names and "reserve_room" in second.tool_names
            [question] = item["snapshot"]["pendingQuestions"]
            return path, question["id"]

        path, question = submit()
        payload = {"question_id": question, "approved": True}
        assert client.get(path).status_code == 401
        assert client.post(path + "/decision", json=payload, headers=MEMBER).status_code == 403
        assert not client.get(path, headers=APPROVER).json()["confirmed"]
        assert client.post(path + "/decision", json=payload, headers=APPROVER).status_code == 200
        assert client.get(path, headers=MEMBER).json()["confirmed"]
        assert not client.get(path, headers=MEMBER).json()["snapshot"]["pendingQuestions"]
        assert client.post(path + "/decision", json=payload, headers=APPROVER).status_code == 409
        assert client.post(path, json=SLOT, headers=MEMBER).status_code == 200
        assert client.post(path, json={**SLOT, "hour": 11}, headers=MEMBER).status_code == 409

        other, question = submit()
        assert client.post(other + "/decision", json={"question_id": question, "approved": False}, headers=APPROVER).status_code == 200
        assert not client.get(other, headers=MEMBER).json()["confirmed"]

        competing, question = submit()
        assert client.post(competing + "/decision", json={"question_id": question, "approved": True}, headers=APPROVER).status_code == 200
        item = client.get(competing, headers=MEMBER).json()
        assert not item["confirmed"]
        assert any("다른 예약" in str(m.get("content")) for m in item["snapshot"]["messages"])
