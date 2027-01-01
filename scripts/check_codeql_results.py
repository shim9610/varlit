#!/usr/bin/env python3
"""Keep high-severity SARIF findings inside the required CI gate as well as GitHub's alert check."""
import argparse
import json
import math
from pathlib import Path


# Known false positives, matched exactly: a rule, the paths it may be in, and
# the names every flagged source must have. `rust/cleartext-logging` treats any
# value named `account` as sensitive; the tests and the benchmark tool key
# their sample records by a field of that name and print it in assertion and
# panic messages. Nothing outside these paths, no other rule and no source of
# another name is exempt, so a real finding still fails the gate.
EXEMPT = [
    {
        'rule': 'rust/cleartext-logging',
        'paths': ('crates/varlit/tests/', 'tools/format-bench/'),
        'sources': {'account', '__varlit_field_account', 'get_account(...)'},
    },
]


def _uris(result):
    return [loc.get('physicalLocation', {}).get('artifactLocation', {}).get('uri')
            for loc in result.get('locations', [])]


def exempt(rule_id, result):
    """Whether `result` is one of the exact false positives in `EXEMPT`."""
    sources = [loc.get('message', {}).get('text')
               for loc in result.get('relatedLocations', []) if 'id' in loc]
    uris = _uris(result)
    for entry in EXEMPT:
        if (rule_id == entry['rule']
                and uris and all(isinstance(u, str) and u.startswith(entry['paths']) for u in uris)
                and sources and all(source in entry['sources'] for source in sources)):
            return True
    return False


def validate(report):
    if report.get('version') != '2.1.0' or not report.get('runs'):
        raise ValueError('missing CodeQL SARIF runs')
    findings = []
    for run in report['runs']:
        driver = run['tool']['driver']
        components = [driver, *run['tool'].get('extensions', [])]
        if driver.get('name') != 'CodeQL' or not any(c.get('rules') for c in components):
            raise ValueError('missing CodeQL rule inventory')
        for component in components:
            ids = [rule['id'] for rule in component.get('rules', [])]
            if len(ids) != len(set(ids)):
                raise ValueError('duplicate CodeQL rule identity in a component')
        for invocation in run.get('invocations', []):
            if invocation.get('executionSuccessful') is False:
                raise ValueError('CodeQL execution failed')
            for key in ['toolExecutionNotifications', 'toolConfigurationNotifications']:
                if any(note.get('level') == 'error' for note in invocation.get(key, [])):
                    raise ValueError('CodeQL reported an analysis error')
        if not isinstance(run.get('results'), list):
            raise ValueError('missing CodeQL result list')
        for result in run['results']:
            reference = result.get('rule', {})
            rule_id = result.get('ruleId', reference.get('id'))
            component_index = reference.get('toolComponent', {}).get('index')
            if component_index is not None:
                if type(component_index) is not int or not 0 <= component_index < len(components) - 1:
                    raise ValueError('invalid SARIF tool component reference')
                candidates = components[component_index + 1].get('rules', [])
            else:
                candidates = [rule for component in components for rule in component.get('rules', [])]
            matches = [rule for rule in candidates if rule['id'] == rule_id]
            if len(matches) != 1:
                raise ValueError('unknown or ambiguous CodeQL rule identity')
            rule = matches[0]
            severity = float(rule.get('properties', {}).get('security-severity', 0))
            if not math.isfinite(severity) or not 0 <= severity <= 10:
                raise ValueError('invalid security severity')
            if (severity >= 7 or result.get('level') == 'error') and not exempt(rule_id, result):
                findings.append(rule_id)
    if findings:
        raise ValueError(f'{len(findings)} blocking CodeQL findings: {sorted(set(findings))}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('sarif', type=Path)
    args = parser.parse_args()
    validate(json.loads(args.sarif.read_text()))
    print('CODEQL: no high/critical security findings or error-level results')


if __name__ == '__main__':
    main()
