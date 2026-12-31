"""Application-owned storage for Runtime(file_store=...)."""

from collections.abc import Awaitable
from typing import Protocol

from ._native import FileRef
from ._records import FileContext, FileWrite, ProviderFile

__all__ = ["FileContext", "FileStore", "FileWrite", "ProviderFile"]


class FileStore(Protocol):
    """Implement these methods as regular or async functions.

    Check the exact revision, caller, destination and purpose at every operation.
    Implement save(ctx, write: FileWrite) to create private outputs. Return a
    FileRef, deduplicate identical writes by key and reject conflicting retries.
    Optional methods can resolve an AG-UI selection with resolve(ctx, id), copy
    a provider result with import_file(ctx, source: ProviderFile), or reconcile
    an interrupted save with lookup(ctx, key). Each returns a FileRef. Only
    lookup can return None when no file was saved.
    """

    def authorize(self, ctx: FileContext, file: FileRef, /) -> bool | Awaitable[bool]:
        """Return True only while this operation is permitted."""
        ...

    def read(self, ctx: FileContext, file: FileRef, /) -> bytes | Awaitable[bytes]:
        """Read an authorized revision for a model, download or write confirmation."""
        ...
