"""Synthetic transcripts for the standard Android runner, not device evidence."""
from pathlib import Path
import runpy
import unittest


runner = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'apps/android/tests/run-api28-smoke.py'))
verify = runner['verify_result']


class Api28Results(unittest.TestCase):
    complete = ('INSTRUMENTATION_RESULT: nf_api=28\n'
                'INSTRUMENTATION_RESULT: nf_target_package=dev.narrafork.connector.debug\n'
                'INSTRUMENTATION_RESULT: nf_web_task_service=passed\n'
                'INSTRUMENTATION_RESULT: stream=\nNF_API28_SMOKE_OK steps=35\n'
                'INSTRUMENTATION_CODE: -1\n')

    def test_accepts_complete_raw_result(self):
        verify(self.complete.replace('\n', '\r\n'))

    def test_rejects_missing_stale_or_inconsistent_evidence(self):
        for field, replacement in [('nf_api=28', 'nf_api=34'), ('connector.debug', 'connector.debug.test'),
                                   ('nf_web_task_service=passed', 'nf_web_task_service=failed'),
                                   ('RESULT: nf_web_task_service', 'STATUS: nf_web_task_service'),
                                   ('NF_API28_SMOKE_OK', 'NF_WEB_TASK_SERVICE_OK'),
                                   ('CODE: -1', 'CODE: -10')]:
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                verify(self.complete.replace(field, replacement))
        for extra in ['INSTRUMENTATION_CODE: -1', 'INSTRUMENTATION_RESULT: nf_web_task_service=passed',
                      'NF_API28_SMOKE_FAILED step=activity.web_task_service']:
            with self.subTest(extra=extra), self.assertRaises(RuntimeError):
                verify(self.complete + extra + '\n')
