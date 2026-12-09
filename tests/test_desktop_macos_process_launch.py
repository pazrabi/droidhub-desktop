import os
import subprocess
import sys
from unittest.mock import patch

import pytest

from desktop.process_flags import NO_CONSOLE
from desktop.scenario_worker import start_run, wait_for_run


@pytest.mark.skipif(sys.platform != 'darwin', reason='macOS Tcl process launch')
def test_tools_and_detached_scenario_worker_use_posix_spawn(tmp_path):
    journal = tmp_path / 'runs.sqlite3'
    with patch.object(os, 'posix_spawn', wraps=os.posix_spawn) as spawn:
        subprocess.run(['/usr/bin/true'], check=True, **NO_CONSOLE)
        run_id = start_run(journal, ['TEST_PHONE'], scenario='readiness', adb_path='/usr/bin/false')
    assert [call.args[0] for call in spawn.call_args_list] == ['/usr/bin/true', sys.executable]
    assert wait_for_run(journal, run_id)['status'] == 'failed'  # The fixture has no Android devices.
