"""Use GEMINI_API_KEY for a live test. Only a local test ledger changes."""
import asyncio
import json
import os
import secrets

from stonetread import Agent, Answer, MemoryStore, Message, ModelParams, Runtime, gemini, tool, ExecutionLimits


async def main() -> None:
    model = os.environ.get("STONETREAD_GEMINI_MODEL", "gemini-3.5-flash-lite")
    slot = secrets.token_hex(5)
    ledger: list[str] = []

    @tool
    async def lookup_slot() -> str:
        """Return the current synthetic room slot ID."""
        return slot

    @tool(approval=True)
    async def reserve_slot(slot_id: str) -> str:
        """Record a slot in the local test ledger and return its receipt."""
        if slot_id != slot or ledger:
            raise ValueError("unexpected or duplicate reservation")
        receipt = secrets.token_hex(6)
        ledger.append(receipt)
        return json.dumps({"receipt": receipt})

    def host() -> Runtime:
        agent = Agent(
            "desk",
            model=f"gemini:{model}",
            tools=[lookup_slot, reserve_slot],
            instructions=(
                "Call lookup_slot once, then reserve_slot with the returned slot ID. "
                "Return a JSON object with the exact receipt from reserve_slot. "
                "Do not add any prefix or invent a value."
            ),
            max_steps=5,
            params=ModelParams(max_tokens=1024, extra={
                "thinkingConfig": {"thinkingLevel": "LOW"},
                "responseMimeType": "application/json",
                "responseJsonSchema": {
                    "type": "object",
                    "properties": {"receipt": {"type": "string", "description": "12 lowercase hex digits"}},
                    "required": ["receipt"],
                    "additionalProperties": False,
                },
            }),
        )
        return Runtime(
            store=store,
            agents=[agent],
            model_providers=[gemini(max_retries=1)],
            limits=ExecutionLimits(operation_max_model_calls=5, operation_timeout=90),
        )

    store = MemoryStore()
    owner = "user:qa"
    async with host() as rt:
        run = await rt.run(
            "rooms", "desk", requested_by=owner,
            messages=[Message.user("Reserve the current test slot.", author=owner)],
        )
        first = await run.wait()
        assert first.outcome == "interrupted", first.error
        [approval] = first.interrupts
        assert approval.tool == "reserve_slot"
        assert json.loads(approval.arguments or "{}") == {"slot_id": slot}
        assert ledger == []
        print(f"{model} before approval: {len(ledger)} reservations")
    # Open a new Runtime to require restoration of the signed calls from the store.
    async with host() as rt:
        resumed = await rt.answer("rooms", [Answer.approve(approval.id)], by=owner)
        answer = await resumed.wait()
        assert answer.outcome == "succeeded", answer.error
        assert resumed.run_id != run.run_id
        assert len(ledger) == 1, "expected one reservation"
        assert json.loads(answer.text) == {"receipt": ledger[0]}, (
            f"already reserved once with receipt {ledger[0]!r}, but the model replied {answer.text!r}"
        )
        print(f"after approval: {len(ledger)} reservation, receipt {ledger[0]}")


if __name__ == "__main__":
    asyncio.run(main())
