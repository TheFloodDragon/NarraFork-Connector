"""Synthetic validator tests, never device evidence."""
import unittest

from capture_device import A, ORIGIN, ROWS, STORES, TARGET, validate


class EvidenceTest(unittest.TestCase):
    def setUp(self):
        self.run_id = 'a' * 32
        rows = []
        for name, view, op, expected in ROWS:
            mount, profile = TARGET[view]
            phase = 'logout' if 'after-logout' in view else 'cold' if '-cold' in view else 'prepare'
            row = dict(phase=phase, step=name, view=view, operation=op, expected=expected, profile=profile,
                       url=ORIGIN + '/nf-' + mount + '/page.html', observed={k: expected for k in STORES})
            if name in ('shared-b-sees-a', 'shared-a-sees-b'):
                row.update(intentionallyShared=True, isolationWouldReject=True)
            rows.append(row)
        views = ['A-reopen', 'B-reopen', 'control-A', 'control-B']
        processes = {p: dict(pid=i, token=str(i) * 32, startedElapsedMs=i * 1000) for i, p in enumerate(['prepare', 'cold', 'logout'], 1)}
        self.r = dict(schema=1, origin=ORIGIN, state='complete', run=self.run_id, localStorageVerdict='pass',
                      device=dict(gms='absent', abis=['test-abi'], model='synthetic'), provider=dict(package='test', version='test'),
                      events=[dict(event='last-window-destroyed', views=['A-1', 'B-1', 'A-2', 'B-2'], remaining=0),
                              dict(event='renderers-terminated', views=views, handles=2, accepted=2, gone={v: dict(didCrash=False) for v in views}),
                              dict(event='explicit-logout', profile=A, deleted=True, absentBeforeRecreation=True, bStillListed=True)],
                      processes=processes, rows=rows, stores={s: dict(matchedAll=True, nonmatchingSteps=[]) for s in STORES})
        self.stops = [dict(phase='cold', before=[1], after=[]), dict(phase='logout', before=[2], after=[])]

    def check(self):
        return validate(self.r, self.run_id, self.stops, 'absent')

    def test_complete(self):
        self.assertFalse(any(self.check().values()))

    def test_same_process_rejected(self):
        self.r['processes']['cold']['token'] = self.r['processes']['prepare']['token']
        with self.assertRaises(ValueError): self.check()

    def test_stop_record_required(self):
        self.stops[0]['after'] = [1]
        with self.assertRaises(ValueError): self.check()

    def test_every_renderer_callback_required(self):
        del self.r['events'][1]['gone']['control-B']
        with self.assertRaises(ValueError): self.check()

    def test_no_surviving_window(self):
        self.r['events'][0]['remaining'] = 1
        with self.assertRaises(ValueError): self.check()

    def test_wrong_binding_rejected(self):
        self.r['rows'][3]['profile'] = A
        with self.assertRaises(ValueError): self.check()

    def test_wrong_mount_rejected(self):
        self.r['rows'][3]['url'] = ORIGIN + '/nf-a/page.html'
        with self.assertRaises(ValueError): self.check()

    def test_cold_write_rejected(self):
        self.r['rows'][17]['operation'] = 'write-a'
        with self.assertRaises(ValueError): self.check()

    def test_constant_expected_on_cold_read_rejected(self):
        self.r['rows'][17]['observed']['localStorage'] = self.r['rows'][17]['expected'] = 'empty'
        with self.assertRaises(ValueError): self.check()

    def test_missing_negative_control_rejected(self):
        self.r['rows'][14]['isolationWouldReject'] = False
        with self.assertRaises(ValueError): self.check()

    def test_wrong_logout_scope_rejected(self):
        self.r['events'][2]['bStillListed'] = False
        with self.assertRaises(ValueError): self.check()

    def test_mismatching_secondary_store_not_promoted(self):
        self.r['rows'][5]['observed']['cookie'] = 'error'
        with self.assertRaises(ValueError): self.check()
        self.r['stores']['cookie'] = dict(matchedAll=False, nonmatchingSteps=['a-after-b-write'])
        self.assertEqual(self.check()['cookie'], ['a-after-b-write'])

    def test_output_outside_roots_is_rejected(self):
        from capture_device import WORKSPACE, checked_output
        with self.assertRaises(ValueError): checked_output(WORKSPACE / 'unexpected-output')

    def test_output_traversal_and_root_itself_are_rejected(self):
        from capture_device import OUTPUT_ROOTS, checked_output
        root = OUTPUT_ROOTS[0]
        self.assertEqual(checked_output(root / 'gms-run-01'), root / 'gms-run-01')
        for path in (root, root / '..' / 'escaped', root / 'CON'):
            with self.assertRaises(ValueError): checked_output(path)

    def test_output_symlink_redirect_is_rejected(self):
        import tempfile
        from pathlib import Path
        from capture_device import WORKSPACE, checked_output
        parent = WORKSPACE / 'apps/android/probe/build'; parent.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=parent) as d:
            root = Path(d) / 'approved'; root.mkdir()
            outside = Path(d) / 'outside'; outside.mkdir()
            try: (root / 'link').symlink_to(outside, target_is_directory=True)
            except OSError as e: self.skipTest(str(e))
            with self.assertRaises(ValueError): checked_output(root / 'link' / 'new', (root,))
            self.assertFalse((outside / 'new').exists())

    def test_unsupported_not_accepted(self):
        self.r['state'] = 'unsupported'
        with self.assertRaises(ValueError): self.check()


if __name__ == '__main__': unittest.main()
