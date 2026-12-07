from unittest.mock import Mock

import pytest

from desktop.android_ui import AndroidUIError, dismiss_popup, dump_ui, parse_ui_tree, wait_for_element


def test_dump_reads_fresh_xml_decodes_attributes_and_checks_popup_package():
    calls = []

    def shell(args, timeout):
        calls.append(args)
        if args[0] == 'cat':
            return '''<hierarchy>
                <node package="arbitrary.app" resource-id="android:id/button1" text="OK" bounds="[0,0][9,9]"/>
                <node package="com.android.vpndialogs" resource-id="android:id/button1" text="OK"
                      content-desc="Connectivity &amp; security" bounds="[10,20][30,40]"/>
            </hierarchy>'''
        return ''

    tree = dump_ui(shell)
    assert tree.find(content_desc='Connectivity & security').center == (20, 30)
    assert [args[0] for args in calls] == ['uiautomator', 'cat', 'rm']
    assert calls[0][-1] == calls[1][-1] == calls[2][-1]
    tap = Mock()
    assert dismiss_popup(tree, package='com.android.vpndialogs', resource_id='android:id/button1',
                         labels=frozenset({'ok'}), tap=tap)
    tap.assert_called_once_with(20, 30)


def test_wait_for_element_can_cancel_without_an_adb_call():
    shell = Mock()
    with pytest.raises(AndroidUIError):
        wait_for_element(shell, resource_id='x', cancelled=lambda: True)
    shell.assert_not_called()


def test_rejects_doctype_and_invalid_coordinates():
    with pytest.raises(AndroidUIError):
        parse_ui_tree('<!DOCTYPE hierarchy><hierarchy/>')
    assert parse_ui_tree('<hierarchy><node bounds="[10,20][5,40]"/></hierarchy>').nodes[0].center is None


def test_screenshot_is_opt_in_and_keeps_original_error():
    from desktop.android_ui import screenshot_on_error

    capture, retain = Mock(return_value=b'png'), Mock()
    with screenshot_on_error(capture, retain):
        pass
    capture.assert_not_called()
    with pytest.raises(ValueError, match='original failure'):
        with screenshot_on_error(capture, retain):
            raise ValueError('original failure')
    retain.assert_called_once_with(b'png')
