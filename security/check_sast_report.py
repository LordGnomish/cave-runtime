"""Redacted summary and fail-closed Semgrep result/coverage gate."""
from __future__ import annotations

import argparse
import json
import math
from pathlib import Path, PurePosixPath
import sys

SUFFIXES={'.rs','.py'}
# Fixed public categories. Never print raw check_id, path, location or match.
RULE_CLASSES={
    'cave-runtime-rust-tls-verification-disabled':'rust_tls_verification',
    'cave-runtime-rust-shell-command':'rust_shell_invocation',
    'cave-runtime-python-unsafe-execution':'python_dynamic_execution',
    'cave-runtime-python-unsafe-deserialization':'python_deserialization',
}


def class_counts(results: list) -> dict:
    counts={name:0 for name in RULE_CLASSES.values()}
    counts['unclassified']=0
    for result in results:
        raw=result.get('check_id') if isinstance(result,dict) else None
        category='unclassified'
        if isinstance(raw,str):
            for rule,name in RULE_CLASSES.items():
                # Semgrep may namespace local rule IDs by configuration path.
                if raw==rule or raw.endswith('.'+rule):
                    category=name
                    break
        counts[category]+=1
    return counts


def clean_path(name: str) -> str:
    if name.startswith('/src/'):
        name=name[len('/src/'):]
    if name.startswith('./'):
        name=name[2:]
    p=PurePosixPath(name)
    if not name or p.is_absolute() or '..' in p.parts or any(ord(c)<32 for c in name):
        raise ValueError('unsafe report path')
    return p.as_posix()


def verdict(expected: set[str], report: dict, scanner_exit: int) -> dict:
    """Never return snippets/messages from the scanner (may contain secrets)."""
    if not isinstance(report,dict):
        raise ValueError('invalid report object')
    scanned=report.get('paths',{}).get('scanned')
    results=report.get('results')
    errors=report.get('errors')
    if not isinstance(scanned,list) or not isinstance(results,list) or not isinstance(errors,list) or not all(isinstance(p,str) for p in scanned):
        raise ValueError('missing or malformed report coverage/results/errors')
    actual={clean_path(p) for p in scanned}
    expected={clean_path(p) for p in expected}
    coverage={suffix:{'expected':sum(p.endswith(suffix) for p in expected),'scanned':sum(p.endswith(suffix) for p in actual&expected)} for suffix in sorted(SUFFIXES)}
    missing=expected-actual
    if not all(v['expected']>0 for v in coverage.values()):
        raise ValueError('expected language missing from checkout inventory')
    # All configured rules are ERROR; fail on every finding, every scanner error,
    # incomplete selected-file coverage, nonzero exit, or malformed report.
    return {'coverage':coverage,'missing_count':len(missing),'finding_count':len(results),'rule_class_counts':class_counts(results),'scanner_error_count':len(errors),'scanner_exit':scanner_exit,'pass':not missing and not results and not errors and scanner_exit==0}


def strict_json(raw: str) -> object:
    def pairs(items):
        value={}
        for key,item in items:
            if key in value:
                raise ValueError('duplicate report JSON key')
            value[key]=item
        return value
    def no_constant(_):
        raise ValueError('nonfinite report JSON number')
    def finite_float(value):
        number=float(value)
        if not math.isfinite(number):
            raise ValueError('nonfinite report JSON number')
        return number
    return json.loads(raw,object_pairs_hook=pairs,parse_constant=no_constant,parse_float=finite_float)


def main() -> int:
    p=argparse.ArgumentParser()
    p.add_argument('--tracked',type=Path,required=True)
    p.add_argument('--report',type=Path,required=True)
    p.add_argument('--exit-code',type=int,required=True)
    p.add_argument('--summary',type=Path,required=True)
    args=p.parse_args()
    try:
        names=[b.decode('utf-8',errors='strict') for b in args.tracked.read_bytes().split(b'\x00') if b]
        expected={n for n in names if PurePosixPath(n).suffix in SUFFIXES}
        report=strict_json(args.report.read_text(encoding='utf-8'))
        result=verdict(expected,report,args.exit_code)
    except (OSError,ValueError,TypeError,AttributeError):
        result={'pass':False,'reason':'scanner report or tracked coverage inventory invalid','scanner_exit':args.exit_code}
    args.summary.write_text(json.dumps(result,sort_keys=True,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(result,sort_keys=True))
    return 0 if result['pass'] else 1

if __name__=='__main__':
    raise SystemExit(main())
