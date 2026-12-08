"""Standalone live relocation preserves running work and background commands."""
import sys
from release_check import check

active = {'attached': True, 'status': {'type': 'active', 'activeFlags': []},
          'active_turn': 'in-flight', 'terminals': True}
check(sys.argv[1], active, cancel=True)
check(sys.argv[1], active)
print('Active turn and background command survived the confirmed standalone move.')
