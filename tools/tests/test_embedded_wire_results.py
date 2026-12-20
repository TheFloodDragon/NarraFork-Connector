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
TAB = ('multi_tab_close multi_tab_revoke').split()
REVOKE = ('background_close background_clear lock_revoke process_loss pending_cancel').split()
WIRE = ('home_resume pending_open_home preload_http preload_socks preload_http_outage preload_socks_outage '
        'background_close background_clear lock_revoke process_loss pending_cancel multi_tab_close multi_tab_revoke '
        'pending_manager_cancel').split()


def sample():
    counts = dict(cold_processes=19, shutdown_broadcasts=17, shutdown_receipts=2, http_absolute_requests=4,
                  socks_connections=2, socks_domain_connections=1, proxy_failure_observations=2,
                  proxy_live_failure_observations=2, proxy_load_errors=0, restricted_domain_observations=2,
                  restricted_domain_proxy_requests=0, proxy_observation_ms=15000, passed_steps=72)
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
            item['openSiteClick'] = 15 if name == 'home_resume' else 0
        elif name.endswith('_outage'):
            item = dict(home=20, pid=pid, denials=1, originRequests=0, quietMs=15000)
        elif name == 'pending_manager_cancel':
            item = dict(start=10, home=20, registered=True, requests=0, ready=0, quietMs=12000, returnQuietMs=2500)
        elif name in TAB:
            if name == 'multi_tab_close':
                item = dict(start=10, firstLoaded=20, secondLoaded=30, firstReturned=40, secondReturned=50, returnedAgain=60,
                            closeB=70, finalClose=80, gone=90, ownerPid=pid, exit='shutdown', nonFinalReceipt=False,
                            nonFinalShutdown=False, finalReceipt=True, finalShutdown=False, firstMemory=f'{2*i:032x}',
                            secondMemory=f'{2*i + 1:032x}', firstLoadingProgress=True, firstLoadedProgress=True,
                            secondLoadingProgress=True, secondLoadedProgress=True, firstDocuments=1, secondDocuments=1,
                            firstPulses=2, secondPulses=3,
                            firstRequestsBeforeClose=10, firstRequestsAfterClose=15, secondRequestsBeforeClose=10,
                            secondRequestsAfterQuiet=12, quietMs=2500, shutdownQuietMs=1500)
            else:
                item = dict(start=10, firstLoaded=20, secondLoaded=30, firstReturned=40, secondReturned=50, returnedAgain=60,
                            home=70, permissionAttempt=80, stop=90, revoked=100, gone=110, ownerPid=pid, exit='shutdown',
                            shutdownReceipt=True, shutdownEvent=False, servicePermissionDenied=True, firstMemory=f'{2*i:032x}',
                            secondMemory=f'{2*i + 1:032x}', firstLoadingProgress=True, firstLoadedProgress=True,
                            secondLoadingProgress=True, secondLoadedProgress=True, firstDocuments=1, secondDocuments=1,
                            firstPulses=2, secondPulses=3,
                            denialTrafficFirstBefore=5, denialTrafficFirstAfter=7, denialTrafficSecondBefore=5,
                            denialTrafficSecondAfter=8, firstRequestsBeforeStop=12, firstRequestsAfterStop=13,
                            secondRequestsBeforeStop=13, secondRequestsAfterStop=14, quietMs=2500, returnQuietMs=2500)
        else:
            pending = name == 'pending_cancel'
            item = dict(home=20, firstReport=0 if pending else 30, priorRequest=40, stop=50, revoked=60,
                        lateRelease=70, gone=80, pid=pid, documents=1, priorReports=int(not pending), lateReports=0, lateRequests=0,
                        quietMs=2500, returnQuietMs=2500, exit='killed' if name == 'process_loss' else 'shutdown')

        if name in TAB:
            root_counts = {'document': 3 if name == 'multi_tab_close' else 2}
            first_counts = {'document': 1, 'script': 1, 'subresource': 1, 'challenge': 2, 'report': 2, 'pulse': 2}
            second_counts = dict(first_counts)
            if name == 'multi_tab_close':
                first_requests, second_requests = item['firstRequestsAfterClose'], item['secondRequestsAfterQuiet']
            else:
                first_requests, second_requests = item['firstRequestsAfterStop'], item['secondRequestsAfterStop']
            second_counts['pulse'] = item['secondPulses']
            records = [
                dict(bindingId=f'{i:08x}-1234-4abc-8abc-{1:012x}', requests=root_counts['document'], boundRequests=0,
                     pulseMemoryMatches=0, pulseMemoryMismatches=0, hits=sum(root_counts.values()), counts=root_counts),
                dict(bindingId=f'{i:08x}-1234-4abc-8abc-{2:012x}', requests=first_requests, boundRequests=first_requests,
                     pulseMemoryMatches=first_counts['pulse'], pulseMemoryMismatches=0,
                     hits=sum(first_counts.values()), counts=first_counts),
                dict(bindingId=f'{i:08x}-1234-4abc-8abc-{3:012x}', requests=second_requests, boundRequests=second_requests,
                     pulseMemoryMatches=second_counts['pulse'], pulseMemoryMismatches=0,
                     hits=sum(second_counts.values()), counts=second_counts),
            ]
            item['launcherReturn'] = dict(request=35, recentsHome=51, recentsShown=52, home=53, homeQuietMs=1500, stopped=54, flags=0x10200000,
                                          shown=56, release=57, tap=58, report=59, sameActivity=True, sameRecord=True,
                                          taskBefore=42, taskAtHome=42, taskAfter=42, pidBefore=pid, pidAtHome=pid, pidAfter=pid,
                                          selectedBefore=2, selectedAfter=2, overviewSelected=2, visibility='visible', trustedTap=True,
                                          bindingId=records[2]['bindingId'], memory=item['secondMemory'], rootDocuments=2,
                                          firstDocuments=1, secondDocuments=1)
            item['launcherReturn']['return'] = 55
            # Insert the observed 1500 ms interval into the ordered nanoTime samples.
            for field in ('stopped', 'return', 'shown', 'release', 'tap', 'report'):
                item['launcherReturn'][field] += 1_500_000_000
            for field in ('returnedAgain', 'closeB', 'finalClose', 'home', 'permissionAttempt', 'stop', 'revoked', 'gone'):
                if field in item:
                    item[field] += 1_500_000_000
        else:
            if name in WIRE[:4]:
                observed = {'document': 1, 'script': 1, 'subresource': 1, 'challenge': 2, 'report': 2}
                requests, bound_requests = 10, 9
            elif name.endswith('_outage') or name == 'pending_manager_cancel':
                observed, requests, bound_requests = {}, 0, 0
            elif name == 'pending_cancel':
                observed, requests, bound_requests = {'document': 1}, 1, 0
            else:
                observed = {'document': 1, 'script': 1, 'subresource': 1, 'challenge': 1, 'report': 1}
                requests, bound_requests = 8, 7
            records = [dict(bindingId=f'{i:08x}-1234-4abc-8abc-{1:012x}', requests=requests,
                            boundRequests=bound_requests, pulseMemoryMatches=0, pulseMemoryMismatches=0,
                            hits=sum(observed.values()), counts=observed)]
        fixture_pid = pid
        item['fixtureEvidence'] = dict(pid=fixture_pid, pidRole='instrumentation' if name == 'pending_manager_cancel' else 'browser',
                                       requestTotal=sum(record['requests'] for record in records),
                                       hitTotal=sum(record['hits'] for record in records), stages=records)
        out['nf_wire_' + name] = item
    return out


def current_sample():
    """Include v2 preload, notification and revoke timing alongside the new launcher evidence."""
    data = sample()
    for name in WIRE:
        item = data['nf_wire_' + name]
        current = name in ('background_close', 'pending_cancel')
        item.update(lifecycleVersion=2, backgroundMode='all' if name in TAB else 'current' if current else 'off')
        if name in WIRE[:4]:
            preload = name.startswith('preload_')
            item.update(noWebTask=True, homeQuietMs=1500, firstWindow='manager' if preload else 'browser',
                        preloadTrigger={'preload_http': 'manual', 'preload_socks': 'automatic'}.get(name, 'none'),
                        notificationsEnabled=name not in ('pending_open_home', 'preload_http'))
            if name == 'pending_open_home':
                item['return'] = 30
                item.update(shown=36, documentRelease=37)
            else:
                item.update(home=75, documentRelease=36 if preload else 0)
        elif name.endswith('_outage'):
            item.update(noWebTask=True, proxyAttempt=10, preShowQuietMs=750)
        elif name in REVOKE:
            item.update(shown=10, silentCheckAt=15 if current else 0, noWebTask=True,
                        preShowQuietMs=750 if current else 0, permissionLoss=None)
            if name == 'background_close':
                item['permissionLoss'] = dict(lost=41, enabled=42, shown=44, silentCheckAt=45, home=46,
                                              deniedQuietMs=1500, unpresentedQuietMs=1500, pid=item['pid'], documents=1)
                item['permissionLoss']['return'] = 43
            elif name == 'pending_cancel':
                item['priorRequest'] = 5
            else:
                item['home'] = 45
        elif name in TAB:
            item.update(shown=12, silentCheckAt=15, preShowQuietMs=750, noWebTask=True)
        elif name == 'pending_manager_cancel':
            item.update(noWebTask=True, disconnect=dict(priorRequest=10, stop=20, lateRelease=30, gone=40,
                        preShowQuietMs=750, quietMs=2500, documents=1, lateReports=0, lateRequests=0, pid=3000))
    return data


def transcript(fields):
    rows = ['INSTRUMENTATION_RESULT: ' + key + '=' + (json.dumps(value) if isinstance(value, dict) else str(value))
            for key, value in fields.items()]
    marker = f"NF_EMBEDDED_SMOKE_OK steps={fields['nf_passed_steps']} cases={len(LEGACY + WIRE)}"
    return '\n'.join(rows + ['INSTRUMENTATION_RESULT: stream=', marker, 'INSTRUMENTATION_CODE: -1', ''])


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

    def test_complete_receipt_preserves_scope_and_all_31_cases(self):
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

    def test_home_requires_the_selected_server_button_before_navigation(self):
        for clicked in (False, None, 10, 35):
            self.invalid('home_resume', {'openSiteClick': clicked})
        self.invalid('preload_http', {'openSiteClick': 15})
        self.data['nf_wire_home_resume'].pop('openSiteClick')
        self.reject(self.data)

    def test_both_preloads_require_delayed_document_and_each_proxy_hop(self):
        for name in ['preload_http', 'preload_socks']:
            self.invalid(name, dict(documentRelease=19, firstRequest=29, earlyBrowserWindows=1, relayDocuments=0,
                         relayChallenges=1, relayReports=1, prior={}, saved={'cookie': 'other'}))
        self.invalid('pending_open_home', dict(documentRelease=0, firstReport=81))

    def test_each_revoke_requires_prior_traffic_exit_and_silence_after_return(self):
        for name in REVOKE:
            self.invalid(name, dict(gone=69, revoked=49, lateRelease=59, priorRequest=51, lateReports=1, lateRequests=1,
                         quietMs=2499, returnQuietMs=2499, documents=0))
        self.invalid('pending_cancel', dict(priorReports=1, firstReport=30))
        self.invalid('background_close', dict(priorReports=0, firstReport=0, exit='killed'))
        self.invalid('process_loss', dict(exit='shutdown'))

    def test_early_cancel_and_two_outages_cannot_pass_vacuously(self):
        self.invalid('pending_manager_cancel', dict(registered=False, ready=1, requests=1, home=10, quietMs=11999, returnQuietMs=1))
        for name in WIRE[4:6]:
            self.invalid(name, dict(denials=0, originRequests=1, quietMs=14999, pid=0))

    def test_tab_close_and_revoke_evidence_cannot_pass_vacuously(self):
        self.invalid('multi_tab_close', dict(firstDocuments=2, secondDocuments=0, firstMemory='invalid-memory',
                    firstLoadingProgress=False, nonFinalReceipt=True, finalReceipt=False, secondRequestsAfterQuiet=0,
                    firstRequestsAfterClose=9, quietMs=2499, exit='killed'))
        self.invalid('multi_tab_revoke', dict(servicePermissionDenied=False, shutdownReceipt=False,
                    firstPulses=0, secondPulses=0, returnQuietMs=2499, firstRequestsAfterStop=11))

    def test_current_instrumentation_requires_both_launcher_returns_and_button(self):
        self.data = current_sample()
        result = smoke.result_fields(transcript(self.data))
        self.assertEqual(result['wire']['home_resume']['openSiteClick'], 15)
        self.invalid('home_resume', {'openSiteClick': 0})
        for name in TAB:
            resume = result['wire'][name]['launcherReturn']
            self.assertEqual(resume['selectedAfter'], 2)
            self.invalid(name, {'backgroundMode': 'current', 'launcherReturn': dict(resume, sameActivity=False)})

    def test_silent_rendering_rejects_legacy_foreground_notices(self):
        self.data = current_sample()
        for name in ('background_close', 'pending_cancel', *TAB):
            self.invalid(name, {'noWebTask': False, 'silentCheckAt': 0})
            data = copy.deepcopy(self.data)
            item = data['nf_wire_' + name]
            item['notificationAt'] = item.pop('silentCheckAt')
            self.reject(data)

    def test_each_launcher_return_field_is_required(self):
        for name in TAB:
            key = 'nf_wire_' + name
            self.invalid(name, {'launcherReturn': None})
            missing = copy.deepcopy(self.data)
            missing[key].pop('launcherReturn')
            self.reject(missing)
            for field in self.data[key]['launcherReturn']:
                with self.subTest(case=name, missing=field):
                    data = copy.deepcopy(self.data)
                    data[key]['launcherReturn'].pop(field)
                    self.reject(data)

    def test_launcher_requires_the_same_browser_second_tab_and_trusted_touch(self):
        for name in TAB:
            key = 'nf_wire_' + name
            item = self.data[key]
            resume = item['launcherReturn']
            changes = dict(request=41, recentsHome=50, recentsShown=51, home=50, homeQuietMs=1499, stopped=52, flags=0x10000000,
                           shown=resume['return'], release=resume['shown'], tap=resume['release'],
                           report=item['returnedAgain'], sameActivity=False, sameRecord=1,
                           taskBefore=0, taskAtHome=43, taskAfter=44, pidBefore=1, pidAtHome=2, pidAfter=3,
                           selectedBefore=1, selectedAfter=1, overviewSelected=1, trustedTap=1, visibility='hidden',
                           memory=item['firstMemory'], bindingId=item['fixtureEvidence']['stages'][1]['bindingId'],
                           rootDocuments=3, firstDocuments=True, secondDocuments=2)
            changes['return'] = 52
            for field, value in changes.items():
                with self.subTest(case=name, changed=field):
                    data = copy.deepcopy(self.data)
                    data[key]['launcherReturn'][field] = value
                    self.reject(data)

    def test_launcher_rejects_replays_and_reloads_even_with_consistent_totals(self):
        item = self.data['nf_wire_multi_tab_close']
        other = self.data['nf_wire_multi_tab_revoke']
        self.invalid('multi_tab_revoke', {'firstMemory': item['secondMemory']})
        self.invalid('multi_tab_close', {'launcherReturn': dict(item['launcherReturn'], flags=0x14200000)})
        self.invalid('multi_tab_revoke', {'launcherReturn': dict(other['launcherReturn'], sameActivity=1)})
        for name in TAB:
            for index, resource in ((0, 'document'), (1, 'script'), (2, 'subresource'), (2, 'document')):
                with self.subTest(case=name, stage=index, resource=resource):
                    data = copy.deepcopy(self.data)
                    proof = data['nf_wire_' + name]['fixtureEvidence']
                    stage = proof['stages'][index]
                    stage['counts'][resource] += 1
                    stage['hits'] += 1
                    proof['hitTotal'] += 1
                    if index == 0:
                        stage['requests'] += 1
                        proof['requestTotal'] += 1
                    self.reject(data)

    def test_wire_records_require_unique_fixture_binding_pid_and_request_totals(self):
        clone = copy.deepcopy(self.data)
        stages = clone['nf_wire_multi_tab_close']['fixtureEvidence']['stages']
        stages[1]['bindingId'] = stages[0]['bindingId']; self.reject(clone)
        clone = copy.deepcopy(self.data)
        clone['nf_wire_multi_tab_revoke']['fixtureEvidence']['pid'] += 1; self.reject(clone)
        clone = copy.deepcopy(self.data)
        clone['nf_wire_multi_tab_close']['fixtureEvidence']['requestTotal'] += 1; self.reject(clone)
        clone = copy.deepcopy(self.data)
        clone['nf_wire_multi_tab_close']['fixtureEvidence']['stages'][1]['boundRequests'] = 0; self.reject(clone)
        clone = copy.deepcopy(self.data)
        clone['nf_wire_multi_tab_close']['fixtureEvidence']['stages'][1]['pulseMemoryMismatches'] = 1; self.reject(clone)
        clone = copy.deepcopy(self.data)
        clone['nf_wire_multi_tab_close']['fixtureEvidence']['stages'][1]['counts']['document'] = 2; self.reject(clone)
        clone = copy.deepcopy(self.data)
        clone['nf_wire_background_close'].pop('fixtureEvidence'); self.reject(clone)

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
                    output.replace('cases=31', 'cases=17'), output.replace('OK steps=72', 'OK steps=71'),
                    output.replace('INSTRUMENTATION_CODE: -1', 'NF_EMBEDDED_SMOKE_FAILED\nINSTRUMENTATION_CODE: -1')):
            with self.assertRaises(RuntimeError):
                smoke.result_fields(bad)


if __name__ == '__main__':
    unittest.main()
