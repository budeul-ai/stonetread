"""Root imports stay small while explicit public paths work in installed wheels."""
import stonetread as st
from stonetread import agui, definition, dispatch, errors, output, store, task


def test_public_modules_export_their_own_names() -> None:
    names = set(st.__all__)
    assert len(names) == len(st.__all__)
    assert all(hasattr(st, name) for name in names)
    assert {"AgentResources", "ToolsetSelection", "WorkerSettings", "ExecutionLimits"} <= names
    assert not hasattr(st, "AgentUses")
    assert not hasattr(st, "MemoryAgents")
    assert not hasattr(definition, "MemoryAgents")
    for module in (definition, store, dispatch, errors, agui, task, output):
        for name in getattr(module, "__all__"):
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
