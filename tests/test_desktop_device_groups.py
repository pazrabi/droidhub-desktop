from pathlib import Path

import pytest

from desktop.device_groups import DeviceGroupError, DeviceGroupStore


def test_group_roundtrip_order_and_duplicate_names(tmp_path: Path):
    path = tmp_path / "groups.json"
    first = DeviceGroupStore(path)
    assert first.list_groups() == {}
    assert not path.exists()

    first.create("  Тестовые  ", ["serial B", "serial A", "serial B"])
    second = DeviceGroupStore(path)
    second.create("Дежурные", ["serial C"])
    with pytest.raises(DeviceGroupError, match="уже существует"):
        first.create("ТЕСТОВЫЕ", ["another"])
    second.delete("тестовые")
    assert list(first.list_groups().items()) == [
        ("Тестовые", ("serial B", "serial A")),
        ("Дежурные", ("serial C",)),
    ]
    first.delete("Тестовые")
    assert second.list_groups() == {"Дежурные": ("serial C",)}


@pytest.mark.parametrize("damaged", [b"\xff", b'{"version":1,"groups":{"same":["a"],"same":["b"]}}'])
def test_group_write_preserves_invalid_file(tmp_path: Path, damaged: bytes):
    path = tmp_path / "groups.json"
    path.write_bytes(damaged)
    store = DeviceGroupStore(path)

    with pytest.raises(DeviceGroupError, match="повреждён"):
        store.create("Стенд", ["serial"])

    assert path.read_bytes() == damaged


def test_group_replace_failure_leaves_prior_file(tmp_path: Path, monkeypatch):
    path = tmp_path / "groups.json"
    store = DeviceGroupStore(path)
    store.create("Старые", ["serial"])
    previous = path.read_bytes()
    before = set(tmp_path.iterdir())

    def fail_replace(*_):
        raise OSError("test failure")

    monkeypatch.setattr("desktop.device_groups.os.replace", fail_replace)
    with pytest.raises(DeviceGroupError, match="Не удалось записать"):
        store.create("Новые", ["another"])

    assert path.read_bytes() == previous
    assert set(tmp_path.iterdir()) == before


def test_group_write_collision_does_not_overwrite(tmp_path: Path):
    path = tmp_path / "groups.json"
    first = DeviceGroupStore(path)
    second = DeviceGroupStore(path)
    first.create("Старые", ["serial"])
    with first._writing():
        with pytest.raises(DeviceGroupError, match="Не удалось записать"):
            second.create("Ожидающие", ["other"])

    second.create("Новые", ["other"])
    assert first.list_groups() == {"Старые": ("serial",), "Новые": ("other",)}
