"""Root imports stay small while explicit public paths work in installed wheels."""
import stonetread as st
from stonetread import agui, definition, dispatch, errors, files, output, store, task


def test_public_modules_export_their_own_names() -> None:
    names = set(st.__all__)
    assert len(names) == len(st.__all__)
    assert all(hasattr(st, name) for name in names)
    assert {"AgentResources", "ToolsetSelection", "WorkerSettings", "ExecutionLimits"} <= names
    assert not hasattr(st, "AgentUses")
    assert not hasattr(st, "MemoryAgents")
    assert not hasattr(definition, "MemoryAgents")
    for module in (definition, store, dispatch, errors, files, agui, task, output):
        for name in getattr(module, "__all__"):
            if module is agui and name == "dispatch":
                # The sibling module configures plans. This function admits a request.
                assert callable(agui.dispatch) and st.dispatch is dispatch
                continue
            assert name not in names and not hasattr(st, name)
            assert hasattr(module, name)
            names.add(name)


def test_native_classes_identify_the_public_import_path() -> None:
    for cls, module in (
        (definition.AgentStore, definition),
        (definition.CheckedAgent, definition),
        (store.MysqlStore, store),
        (task.TaskGraph, task),
        (dispatch.DispatchHandle, dispatch),
    ):
        assert cls.__module__ == module.__name__


def test_agui_is_separate_from_runtime() -> None:
    for name in (
        "receive", "respond", "respond_run", "respond_thread", "respond_with",
        "subscribe", "subscribe_run_text", "subscribe_task", "snapshot", "run_snapshot",
        "watch", "sse", "accept", "accept_with",
    ):
        assert name in agui.__all__ and callable(getattr(agui, name))
        assert not hasattr(st.Runtime, name)
    for old in ("accept_agui", "accept_agui_with", "dispatch_agui"):
        assert not hasattr(st.Runtime, old) and not hasattr(agui, old)
    assert not hasattr(agui, "agui_interrupt")
    assert callable(st.Runtime.dispatch)
    assert callable(st.Runtime.watch_tasks)
