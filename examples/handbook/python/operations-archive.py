import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, agui
from stonetread.errors import ThreadArchivedError, ThreadDeletedError
from stonetread.testing import Pause, Reply, ScriptedProvider


async def main() -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("회의를 마쳤습니다.").pause_after(0, pause)])
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("writer", model="scripted")]
    ) as runtime:
        thread = "ops-archive"
        run = await runtime.run(thread, "writer", messages=[Message.user("회의를 마무리해 줘.")])
        await pause.entered()
        await runtime.archive_thread(thread)
        pause.release()
        assert (await run.wait()).text == "회의를 마쳤습니다."
        try:
            await runtime.append(thread, [Message.user("추가 안건")])
        except ThreadArchivedError as error:
            print(error.code)
        else:
            raise AssertionError("보관한 대화가 입력을 받았습니다.")

        watch = await agui.watch(runtime, [thread]).open()
        try:
            await runtime.delete_thread(thread)
            update = await anext(watch)
            assert update.deleted and update.thread_id == thread
        finally:
            await watch.aclose()
        try:
            await agui.snapshot(runtime, thread)
        except ThreadDeletedError as error:
            print(error.code)
        else:
            raise AssertionError("삭제한 대화가 조회되었습니다.")


if __name__ == "__main__":
    asyncio.run(main())
