"""Publish two print shop definitions without a worker, network or database."""
import asyncio

from stonetread import AgentCatalog, AgentSpec, Runtime
from stonetread.definition import AgentStore, CandidateRef
from stonetread.testing import ScriptedProvider


async def main() -> None:
    model = ScriptedProvider()
    runtime = Runtime(
        catalog=AgentCatalog(models={"studio": ("scripted", "demo")}),
        model_providers=[model],
    )
    validator = await runtime.validator()
    agents = AgentStore()
    press = await validator.check(AgentSpec.from_yaml(
        "key: press-v1\nmodel: studio\ndescription: Estimate paper usage\ninstructions: Count sheets"
    ))
    # The editor may delegate to this press. Use its actual published revision.
    [row] = await agents.install([press], by="editor")
    allowed = [CandidateRef(row.spec.key, row.revision, row.spec.to_dict()["description"])]
    desk = AgentSpec.from_yaml(
        "key: desk-v1\nmodel: studio\ninstructions: Plan a print run\nsubagents: [{key: press-v1}]"
    )
    checked = await validator.check(desk, candidates=allowed)
    assert checked.resources()["subagents"] == ["press-v1"]

    batch = [press, checked]
    saved = await agents.install(batch, by="editor")
    retry = await agents.install(batch, by="editor")
    assert saved[0].revision == row.revision
    assert [entry.to_dict() for entry in retry] == [entry.to_dict() for entry in saved]
    assert not model.requests
    print(f"Published {saved[1].spec.key} revision {saved[1].revision} without a worker")


if __name__ == "__main__":
    asyncio.run(main())
