import importlib
import sys
import sysconfig


def main() -> None:
    free_threaded = sysconfig.get_config_var("Py_GIL_DISABLED") == 1
    before = sys._is_gil_enabled()
    importlib.import_module("stonetread")
    after = sys._is_gil_enabled()
    print(f"free-threaded={free_threaded}, import 전 GIL={before}, import 후 GIL={after}")
    assert before == (not free_threaded), "GIL 플래그를 지정하지 않은 새 프로세스에서 실행하세요."
    assert after == before, "StoneTread를 import하는 동안 GIL 설정이 바뀌었습니다."


if __name__ == "__main__":
    main()
