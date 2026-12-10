"""Parser regressions only: these synthetic transcripts are never emitted as device evidence."""
import copy
import importlib.util
import json
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location('embedded_smoke', ROOT / 'apps/android/tests/run-embedded-smoke.py')
smoke = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(smoke)
LEGACY = ('render direct mount_filter storage_isolation cold_restart http_cache_isolation targeted_clear '
          'clear_other_live stale_close active_clear http_proxy http_fail_closed socks_proxy socks_dns '
          'socks_fail_closed direct_recovery restricted_domains').split()
WIRE = ('home_resume pending_open_home preload_http preload_socks preload_http_outage preload_socks_outage '
        'background_close background_clear lock_revoke process_loss pending_cancel pending_manager_cancel').split()


def sample():
    counts = dict(cold_processes=19, shutdown_broadcasts=17, shutdown_receipts=2, http_absolute_requests=4,
                  socks_connections=2, socks_domain_connections=1, proxy_failure_observations=2,
                  proxy_live_failure_observations=2, proxy_load_errors=0, restricted_domain_observations=2,
                  restricted_domain_proxy_requests=0, proxy_observation_ms=15000, passed_steps=70)
    out = {'nf_' + key: value for key, value in counts.items()}
    out.update(nf_api=28, nf_scope='synthetic_loopback_documents_no_remote_accounts', nf_tls_proxy='not_tested_http_and_ws_only')
    for name in LEGACY + WIRE:
        out['nf_case_' + name] = 'passed'
    for i, name in enumerate(WIRE, 1):
        pid = 2000 + i
        if name in WIRE[:4]:
            staged, preload = name != 'home_resume', name.startswith('preload_')
            nonce = f'{i:032x}'
            c1, c2 = (f'12345678-1234-4000-8000-{2*i+j:012x}' for j in (0, 1))
            storage = ('cookie', 'local', 'indexed')
            marker = 'wire-b' if name == 'preload_socks' else 'wire-a'
            prior = None if name in ('home_resume', 'preload_socks') else marker
            item = dict(start=10, home=20 if staged else 50, documentAt=35, documentRelease=30 if staged else 0,
                        firstRequest=40, firstRelease=60, firstReport=70, shown=90, secondRelease=100, tap=105, trustedTap=True, secondReport=110,
                        firstNonce=nonce, secondNonce=nonce, firstChallenge=c1, secondChallenge=c2, firstProof=c1, secondProof=c2,
                        hiddenPid=pid, shownPid=pid, documents=1, blocked=0, blockedAttempts=1, earlyBrowserWindows=0,
                        relayDocuments=int(preload), relayChallenges=2*int(preload), relayReports=2*int(preload),
                        prior=dict.fromkeys(storage, prior), saved=dict.fromkeys(storage, marker))
            item['return'] = 80
        elif name.endswith('_outage'):
            item = dict(home=20, pid=pid, denials=1, originRequests=0, quietMs=15000)
        elif name == 'pending_manager_cancel':
            item = dict(start=10, home=20, registered=True, requests=0, ready=0, quietMs=12000, returnQuietMs=2500)
        else:
            pending = name == 'pending_cancel'
            item = dict(home=20, firstReport=0 if pending else 30, priorRequest=40, stop=50, revoked=60,
                        lateRelease=70, gone=80, pid=pid, documents=1, priorReports=int(not pending), lateReports=0, lateRequests=0,
                        quietMs=2500, returnQuietMs=2500, exit='killed' if name == 'process_loss' else 'shutdown')
        out['nf_wire_' + name] = item
    return out


def transcript(fields):
    rows = ['INSTRUMENTATION_RESULT: ' + key + '=' + (json.dumps(value) if isinstance(value, dict) else str(value))
            for key, value in fields.items()]
    return '\n'.join(rows + ['INSTRUMENTATION_RESULT: stream=', 'NF_EMBEDDED_SMOKE_OK steps=70 cases=29', 'INSTRUMENTATION_CODE: -1', ''])


class EmbeddedWireResults(unittest.TestCase):
    def setUp(self):
        self.data = sample()

    def reject(self, data):
        with self.assertRaises(RuntimeError):
            smoke.result_fields(transcript(data))

    def invalid(self, name, edits):
        for key, value in edits.items():
            with self.subTest(case=name, key=key):
                data = copy.deepcopy(self.data)
                data['nf_wire_' + name][key] = value
                self.reject(data)

    def test_complete_receipt_preserves_scope_and_all_29_cases(self):
        result = smoke.result_fields(transcript(self.data).replace('\n', '\r\n'))
        self.assertEqual(set(result['cases']), set(LEGACY + WIRE))
        self.assertEqual(set(result['wire']), set(WIRE))
        self.assertEqual(result['counts']['cold_processes'], 19)
        self.assertEqual(result['tlsProxy'], 'not_tested_http_and_ws_only')

    def test_each_case_and_each_real_wire_record_is_required(self):
        for prefix, names in [('nf_case_', LEGACY + WIRE), ('nf_wire_', WIRE)]:
            for name in names:
                with self.subTest(prefix=prefix, case=name):
                    data = dict(self.data); data.pop(prefix + name); self.reject(data)

    def test_original_process_and_proxy_gates_cannot_be_weakened(self):
        for key, value in dict(cold_processes=18, shutdown_receipts=1, shutdown_broadcasts=18, http_absolute_requests=3,
                               socks_connections=1, socks_domain_connections=0, proxy_failure_observations=1,
                               proxy_live_failure_observations=1, proxy_observation_ms=14999,
                               restricted_domain_observations=1, restricted_domain_proxy_requests=1).items():
            with self.subTest(counter=key):
                data = dict(self.data); data['nf_' + key] = value; self.reject(data)

    def test_home_requires_request_before_home_and_report_before_return(self):
        self.invalid('home_resume', dict(home=39, firstRelease=49, firstReport=81, secondRelease=89, tap=111, trustedTap=False,
                    firstProof='wrong', secondNonce='f'*32, shownPid=123, documents=2, blocked=1, blockedAttempts=0))

    def test_both_preloads_require_delayed_document_and_each_proxy_hop(self):
        for name in ['preload_http', 'preload_socks']:
            self.invalid(name, dict(documentRelease=19, firstRequest=29, earlyBrowserWindows=1, relayDocuments=0,
                         relayChallenges=1, relayReports=1, prior={}, saved={'cookie': 'other'}))
        self.invalid('pending_open_home', dict(documentRelease=0, firstReport=81))

    def test_each_revoke_requires_prior_traffic_exit_and_silence_after_return(self):
        for name in WIRE[6:-1]:
            self.invalid(name, dict(gone=69, revoked=49, lateRelease=59, priorRequest=51, lateReports=1, lateRequests=1,
                         quietMs=2499, returnQuietMs=2499, documents=0))
        self.invalid('pending_cancel', dict(priorReports=1, firstReport=30))
        self.invalid('background_close', dict(priorReports=0, firstReport=0, exit='killed'))
        self.invalid('process_loss', dict(exit='shutdown'))

    def test_early_cancel_and_two_outages_cannot_pass_vacuously(self):
        self.invalid('pending_manager_cancel', dict(registered=False, ready=1, requests=1, home=10, quietMs=11999, returnQuietMs=1))
        for name in WIRE[4:6]:
            self.invalid(name, dict(denials=0, originRequests=1, quietMs=14999, pid=0))

    def test_rejects_replayed_identity_and_malformed_or_ambiguous_output(self):
        clone = copy.deepcopy(self.data)
        clone['nf_wire_preload_http']['hiddenPid'] = clone['nf_wire_home_resume']['hiddenPid']
        clone['nf_wire_preload_http']['shownPid'] = clone['nf_wire_home_resume']['hiddenPid']; self.reject(clone)
        for left, right in [('firstNonce', 'secondNonce'), ('firstChallenge', 'firstProof')]:
            data = copy.deepcopy(self.data)
            data['nf_wire_preload_http'][left] = data['nf_wire_preload_http'][right] = data['nf_wire_home_resume'][left]
            self.reject(data)
        for raw in ('{}', 'not-json', '{"pid":1,"pid":2}', '[]'):
            data = dict(self.data); data['nf_wire_process_loss'] = raw; self.reject(data)
        output = transcript(self.data)
        for bad in (output + 'INSTRUMENTATION_CODE: 0\n', output + 'INSTRUMENTATION_RESULT: nf_api=28\n',
                    output.replace('cases=29', 'cases=17'), output.replace('OK steps=70', 'OK steps=69'),
                    output.replace('INSTRUMENTATION_CODE: -1', 'NF_EMBEDDED_SMOKE_FAILED\nINSTRUMENTATION_CODE: -1')):
            with self.assertRaises(RuntimeError):
                smoke.result_fields(bad)


if __name__ == '__main__':
    unittest.main()
