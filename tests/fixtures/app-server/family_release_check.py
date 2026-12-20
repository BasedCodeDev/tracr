"""Exercise family Stop from Activity using disposable Codex clients and PTYs."""
import json
from pathlib import Path
import sys
import tempfile

from pty_support import stop_terminal_host
from release_support import (active, expect_stop_row, fixture, repo, scroll_pages,
                             settings, state, terminal)


parent = '01a20206-cc1c-7902-b7de-aaaaa1234567'
side = '01a20206-cc1c-7902-b7de-bbbbb1234567'
third = '01a20206-cc1c-7902-b7de-ccccc1234567'
delete = b'\x1b[3~'
activity = b'\x1b~'


def chats(home):
    return {path.name: path.read_bytes() for path in (home / 'sessions').glob('*.jsonl')}


def mutations(home):
    requests = (home / 'live_requests.jsonl').read_text().splitlines()
    methods = {'turn/interrupt', 'thread/backgroundTerminals/terminate', 'thread/resume', 'thread/unsubscribe'}
    return [(r['method'], r['params']['threadId']) for line in requests
            if (r := json.loads(line))['method'] in methods]


def change_member(home, tid, **updates):
    members = state(home)['members']
    members[tid].update(updates)
    settings(home, members=members)


def agent_family(condition):
    with tempfile.TemporaryDirectory(prefix='tracr-agents-') as tmp:
        root = Path(tmp)
        project = repo(root)
        members = {
            # Codex can report an older live timestamp than its saved listing.
            tid: dict(title=title, loaded=True, parentThreadId=parent, created_at=index,
                      live_updated_at=index + 5, saved_updated_at=index + 35)
            for index, (tid, title) in enumerate([(side, 'First child'), (third, 'Second child')], 101)
        }
        if condition in ('running', 'direct-child'):
            members[third].update(status=active, active_turn='child-turn')
        elif condition == 'waiting':
            members[third].update(status=dict(type='active', activeFlags=['waitingOnUserInput']),
                                  active_turn='waiting-turn')
        elif condition == 'command':
            members[third]['terminals'] = True
        elif condition in ('partial', 'disconnected', 'became-busy', 'identity-changed'):
            members[side if condition in ('partial', 'disconnected') else third]['attached'] = True
            members['01a20206-cc1c-7902-b7de-ddddd1234567'] = dict(members[third], title='Third child', created_at=103)
        home = fixture(root, project, 'Agent parent', session_id=parent, members=members)
        settings(home, loaded=False, release_delay=1 if condition in ('idle', 'disconnected', 'workspace-to-activity') else 0)
        t = terminal(root, project, [home])
        try:
            workspace = condition.startswith('workspace-')
            if workspace:
                t.expect('Agent parent')
            else:
                t.send(activity)
                t.expect(f'Activity panel ({len(members)})')
                t.select_open_session('Second child' if condition == 'direct-child' else 'Agent parent')
            before = chats(home)
            assert len(before) == 1 + len(members)
            if workspace:
                t.action('Stop session')
            else:
                t.send(delete)
            if condition == 'idle' or workspace:
                if condition == 'workspace-to-activity':
                    expect_stop_row(t, home.name, 'Stopping First child')
                    t.send(activity)
                    expect_stop_row(t, 'First child', 'Releasing', activity=True)
                    expect_stop_row(t, home.name, 'Stopped', activity=True)
                elif workspace:
                    expect_stop_row(t, home.name, 'Stopped')
                    t.send(activity)
                else:
                    for current, sibling, sibling_state in (
                        ('First child', 'Second child', 'Idle'),
                        ('Second child', 'First child', 'Stopped'),
                    ):
                        expect_stop_row(t, current, 'Releasing', activity=True)
                        rows = t.activity_items()
                        assert any(f'Stopping {current}… · Agent parent' in row for row in rows), rows
                        assert any(sibling in row and sibling_state in row for row in rows), rows
                    expect_stop_row(t, home.name, 'Stopped', activity=True)
                t.expect('No open sessions')
                assert not any(m['loaded'] for m in state(home)['members'].values())
            elif condition == 'direct-child':
                expect_stop_row(t, 'Second child', 'Stopped', activity=True)
                assert ('turn/interrupt', third) in mutations(home)
                assert not state(home)['members'][third]['loaded']
                assert state(home)['members'][side]['loaded']
                assert all(key == third for _, key in mutations(home))
            elif condition == 'disconnected':
                expect_stop_row(t, 'Second child', 'Releasing', activity=True)
                change_member(home, side, loaded=False)
                expect_stop_row(t, home.name, 'Stopped', activity=True)
                t.expect('No open sessions')
                assert sorted(key for method, key in mutations(home) if method == 'thread/unsubscribe') == sorted(members)
            elif condition in ('became-busy', 'identity-changed'):
                last = next(reversed(members))
                t.wait(lambda: ('thread/unsubscribe', third) in mutations(home))
                if condition == 'became-busy':
                    change_member(home, last, status=active, active_turn='new-turn')
                else:
                    change_member(home, last, created_at=201)
                reason = 'Still running' if condition == 'became-busy' else 'Unverified'
                expect_stop_row(t, 'Third child', reason, activity=True)
                expect_stop_row(t, 'Second child', 'Still running', activity=True)
                expect_stop_row(t, home.name, 'Stopped', activity=True)
                final = state(home)['members']
                assert not final[side]['loaded'] and final[third]['loaded'] and final[last]['loaded']
                assert ('thread/resume', last) not in mutations(home)
            elif condition == 'partial':
                expect_stop_row(t, home.name, 'Stopped', activity=True)
                expect_stop_row(t, 'First child', 'Still running', activity=True)
                final = state(home)['members']
                assert {key for key, member in final.items() if member['loaded']} == {side}
                assert sorted(key for method, key in mutations(home) if method == 'thread/unsubscribe') == sorted(members)
            else:
                expect_stop_row(t, home.name, 'Stopped', activity=True)
                expect_stop_row(t, 'Second child', 'Stopped', activity=True)
                assert not any(m['loaded'] for m in state(home)['members'].values())
                if condition in ('running', 'waiting'):
                    assert ('turn/interrupt', third) in mutations(home)
                if condition == 'command':
                    assert ('thread/backgroundTerminals/terminate', third) in mutations(home)
            assert chats(home) == before
        finally:
            t.close()


def launch(t, title):
    t.send(activity)
    t.select_open_session(title)
    t.send(b'\r')
    t.wait(lambda: 'Activity panel (' not in t.text() and not t.workspace_visible())
    t.expect('DISPOSABLE IDLE CODEX TERMINAL')


def terminal_family(case):
    with tempfile.TemporaryDirectory(prefix='tracr-chats-') as tmp:
        root = Path(tmp)
        project = repo(root)
        members = {side: dict(title='Build chat', loaded=True, attached=True,
                              created_at=101, attachedToThreadId=parent)}
        if case in ('three', 'membership', 'joining'):
            members[third] = dict(title='Review chat', loaded=True, attached=True,
                                  created_at=102, attachedToThreadId=parent)
        switches = {'0': parent, '1': side, '2': third}
        if case not in ('separate', 'overlay'):
            for m in members.values():
                m['shared_terminal'] = parent
            members[side]['terminals'] = True
            if case == 'three':
                members[third].update(status=active, active_turn='review-turn')
        if case == 'overlay':
            members.clear()
        home = fixture(root, project, 'Main chat', session_id=parent, managed=True,
                       attached=True, members=members, terminal_switches=switches)
        t = terminal(root, project, [home])
        try:
            if case == 'separate':
                launch(t, 'Build chat')
                t.wait((home / ('terminal-started-' + side)).exists)
            launch(t, 'Main chat')
            t.wait((home / 'terminal-started').exists)
            saved = chats(home)
            if case not in ('separate', 'overlay'):
                for key, tid in switches.items():
                    if tid in members:
                        t.send(key.encode())
                        t.expect('Viewing ' + tid)
                t.send(b'0')
                t.expect('Viewing ' + parent)
            if case == 'joining':
                change_member(home, third, loaded=False)
            t.send(activity)
            t.select_open_session('Main chat')
            t.send(delete)
            if case not in ('separate', 'overlay'):
                reviewed = {tid: m for tid, m in state(home)['members'].items() if m['loaded']}
                label = 'Stop all 3 chats' if len(reviewed) == 2 else 'Stop both chats'
                t.expect(label)
                review = ' '.join(scroll_pages(t, 0, 'Stop session').split())
                assert all(m['title'] in review for m in reviewed.values()), review
                assert 'Main chat' in review and 'Build chat' in review, review
                build_work = review.split('Build chat', 1)[1].split('Review chat', 1)[0]
                assert 'sleep 300' in build_work, review
                if case == 'three':
                    assert 'review-turn' in review.split('Review chat', 1)[1], review
                assert not mutations(home) and not (home / 'terminal-closed').exists()
                before_cancel = state(home)['members']
                t.send(b'\x1b')
                t.wait(lambda: label not in t.text())
                assert state(home)['members'] == before_cancel and not mutations(home)
                t.send(delete)
                t.expect(label)
                if case == 'work':
                    command = dict(processId='p2', itemId='i2', command='sleep 500', cwd=str(project))
                    change_member(home, side, terminals=[command])
                elif case == 'membership':
                    change_member(home, third, loaded=False)
                elif case == 'joining':
                    change_member(home, third, loaded=True)
                t.send(b'\t\r')
                if case in ('work', 'membership', 'joining'):
                    refreshed = {'work': 'sleep 500', 'membership': 'Stop both chats',
                                 'joining': 'Stop all 3 chats'}
                    t.expect(refreshed[case])
                    if case == 'joining':
                        assert 'Review chat' in scroll_pages(t, 0, 'Stop session')
                    assert not mutations(home) and not (home / 'terminal-closed').exists()
                    t.send(b'\t\r')
            expect_stop_row(t, home.name, 'Stopped', activity=True)
            assert (home / 'terminal-closed').exists() and not state(home)['loaded']
            if case == 'separate':
                t.expect('Activity panel (1)')
                # The stopped parent may remain as the open side chat’s ancestor.
                t.select_open_session('Build chat')
                assert state(home)['members'][side]['loaded']
                assert not (home / ('terminal-closed-' + side)).exists()
            else:
                t.expect('No open sessions')
                assert not any(m['loaded'] for m in state(home)['members'].values())
                if members:
                    assert ('thread/backgroundTerminals/terminate', side) in mutations(home)
                    assert not state(home)['members'][side]['terminals']
                if case == 'three':
                    assert ('turn/interrupt', third) in mutations(home)
                    assert 'active_turn' not in state(home)['members'][third]
            assert chats(home) == saved
        finally:
            t.close()
            stop_terminal_host()


def profile_release(case):
    with tempfile.TemporaryDirectory(prefix='tracr-profile-release-') as tmp:
        root = Path(tmp)
        project = repo(root)
        # The proxy resume reports a legacy profile, unlike this saved rollout.
        changed = case == 'profile-changed'
        retained = case == 'profile-retained'
        home = fixture(root, project, 'Profile check', session_id=parent, attached=retained,
                       recorded_profile=':workspace',
                       **({'profile_after_unsubscribe': ':read-only'} if changed else {}))
        t = terminal(root, project, [home])
        try:
            t.expect('Profile check')
            before = chats(home)
            assert b':workspace' in before['fixture.jsonl']
            t.action('Stop session')
            outcome = ('Saved permission profile changed' if changed else
                       'Still loaded' if retained else 'Stopped')
            expect_stop_row(t, home.name, outcome)
            assert mutations(home) == [('thread/resume', parent), ('thread/unsubscribe', parent)]
            assert state(home)['loaded'] == retained
            if changed:
                assert b':read-only' in chats(home)['fixture.jsonl']
            else:
                assert chats(home) == before
        finally:
            t.close()


profile_cases = ('profile-preserved', 'profile-changed', 'profile-retained')
agent_cases = ('idle', 'running', 'direct-child', 'waiting', 'command', 'partial', 'disconnected', 'became-busy', 'identity-changed', 'workspace-menu', 'workspace-to-activity')
terminal_cases = ('overlay', 'separate', 'two', 'three', 'work', 'membership', 'joining')
for scenario in sys.argv[2:] or (*agent_cases, *terminal_cases, *profile_cases):
    if scenario in agent_cases:
        agent_family(scenario)
    elif scenario in terminal_cases:
        terminal_family(scenario)
    elif scenario in profile_cases:
        profile_release(scenario)
    else:
        raise ValueError(f'Unknown family scenario: {scenario}')
    print(f'Family Stop passed ({scenario}).', flush=True)
