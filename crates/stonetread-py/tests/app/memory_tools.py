"""examples/memory.md lines 167-188, as written."""

# ---- examples/memory.md block 2 (lines 168-189) ----
from stonetread import ToolContext, tool


@tool(idempotent=True)
async def memory_read(ctx: ToolContext, path: str) -> str:
    """프로젝트 메모리의 문서 하나를 읽는다. path는 MEMORY.md 색인에 있는 이름이다."""
    db = ctx.data["db"]
    project = await db.project_of(ctx.thread_id)
    doc = await db.memory_doc(project.id, path)
    if doc is None:
        raise LookupError(f"{path}는 이 프로젝트의 메모리에 없다")
    return doc.body


@tool(idempotent=True)
async def memory_write(ctx: ToolContext, path: str, body: str, summary: str) -> str:
    """프로젝트 메모리의 문서 하나를 쓴다. 새 문서면 MEMORY.md 색인에 summary를 한 줄로 더한다."""
    db = ctx.data["db"]
    project = await db.project_of(ctx.thread_id)
    # 판마다 누가(agent), 어느 run에서 고쳤는지 남긴다. 내용이 같으면 새 판을 만들지 않는다.
    rev = await db.write_memory(project.id, path, body, summary, ctx.agent, ctx.run_id)
    return f"{path}를 {rev}판으로 저장했다"
# ---- end of examples/memory.md block 2 ----
