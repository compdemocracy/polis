#!/usr/bin/env python3
"""Every selection an earlier renderer knows renders byte for byte as before.

  test-render-unchanged.py BASE [--image IMAGE] [--no-new-names] [--allow-writer-timeout-change]

BASE is a git revision of this repository (the commit a change is built on).
Its file-server/nginx/render-rust-api.sh and rust-api/ templates are taken
with `git archive`, and both renderers, BASE's and the working tree's, are
run on the same list of selections: nothing, every route name BASE knows
alone and named twice, every subset of the names that share a path with the
participation routes or with each other, the selections the routing and
shadow tests start, names BASE refuses together, unknown names, and bad
upstream and resolver settings. For each, both renderers must exit alike and
write the same two files, byte for byte. Their error lines must be the same
but for the list of known names, which may only have gained the names in
NEW_NAMES. Neither selection may name a NEW_NAMES selector: what this checks
is that a name nobody has selected changes nothing. Use --no-new-names when
both revisions should accept exactly the same names. Use
--allow-writer-timeout-change when comparing a branch whose only intended
template difference is raising proxy_read_timeout from 5s to 9s on postVotes
and postComments: every non-writer selection and every upstreams.conf still
requires exact byte equality, and writer-route locations.conf must match byte
for byte once that exact verified 5s -> 9s template diff is accounted for.

With --image the renderers run in that image (the nginx-proxy image: the
shell, envsubst and awk production renders with); without it, on this host.
"""
import argparse
import difflib
import itertools
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# The names this change adds. A selection that names none of them must render
# what it rendered before.
NEW_NAMES = ('postComments',)
# Names that share a path or a location with each other or with the
# participation routes: every subset of them is rendered.
CROSSED = ('pca2', 'votesRead', 'postVotes', 'votesShadow', 'comments', 'commentsShadow', 'nextComment',
           'votesFamous', 'reportComments', 'metadataQuery', 'version')
# The selections the routing and shadow tests start, in their spellings.
SPELLED = ('', ' ', ',', ' , ,', 'pca2', 'pca2,votesShadow', 'pca2,votesShadow,commentsShadow',
           'commentsShadow,votesShadow,pca2', 'pca2 votesShadow commentsShadow', 'pca2,\tcomments\n',
           'votesShadow,votesShadow', 'commentsShadow,commentsShadow', 'votesRead,votesShadow',
           'votesShadow,votesRead', 'comments,commentsShadow', 'commentsShadow,comments',
           'votesRead,comments,votesShadow,commentsShadow', 'postVotes,votesShadow', 'votesShadow postVotes',
           'commentsShadow,postVotes,votesShadow',
           'commentsShadow,postVotes', 'pca2,conversationPage,robots,adminPage',
           'pca2,conversationPage,votesRead,comments,nextComment', 'votesRead,postVotes,ptptois',
           'bogus', 'pca2,bogus', 'votesreadshadow', 'VotesReadShadow', 'readShadow', 'votesShadows')
# Settings other than the list that change what the renderer does.
SETTINGS = ({}, {'RUST_API_UPSTREAM': 'not a host'}, {'RUST_API_RESOLVER': 'bad;resolver'},
            {'RUST_API_UPSTREAM': 'polis-api:5199'})

# One render per line of the plan: an id, then the settings as NAME=value
# words (tab separated), with the selection last. The driver runs both
# renderers for every line and leaves, for each, exit status, error output
# and the two files.
DRIVER = r'''#!/bin/sh
set -u
work=$1
while IFS='	' read -r id upstream resolver routes; do
  for tree in base new; do
    out="$work/out/$tree/$id"
    mkdir -p "$out/files"
    (
      [ "$upstream" = "-" ] && unset RUST_API_UPSTREAM || export RUST_API_UPSTREAM="$upstream"
      [ "$resolver" = "-" ] && unset RUST_API_RESOLVER || export RUST_API_RESOLVER="$resolver"
      export RUST_API_ROUTES="$routes"
      export API_SERVER_PORT=5000
      sh "$work/$tree/render.sh" "$out/files" >"$out/stdout" 2>"$out/stderr"
      echo $? >"$out/status"
    )
  done
done <"$work/plan.tsv"
'''


def extract(revision, into):
    archive = subprocess.run(['git', '-C', str(ROOT), 'archive', revision, 'file-server/nginx'],
                             check=True, capture_output=True).stdout
    with tempfile.NamedTemporaryFile(suffix='.tar') as file:
        file.write(archive)
        file.flush()
        with tarfile.open(file.name) as tar:
            tar.extractall(into, filter="data")
    return Path(into) / 'file-server/nginx'


def known_names(renderer):
    """The route names a renderer's case arms accept."""
    return set(re.findall(r'^    ([A-Za-z0-9-]+)\)$', renderer, re.M))


def place(source, work, tree, templates_at):
    """The tree's renderer and templates under work/tree, the renderer reading
    its templates from where they are at render time."""
    (work / tree).mkdir()
    shutil.copytree(source / 'rust-api', work / tree / 'rust-api')
    renderer = (source / 'render-rust-api.sh').read_text()
    assert '/etc/nginx/rust-api-templates/' in renderer, 'the renderer\'s template path changed'
    (work / tree / 'render.sh').write_text(
        renderer.replace('/etc/nginx/rust-api-templates/', f'{templates_at}/{tree}/rust-api/'))
    return renderer


def plan(base_names, added_names):
    selections = list(SPELLED)
    for name in sorted(base_names):
        selections += [name, f'{name},{name}']
    for size in range(2, len(CROSSED) + 1):
        selections += [','.join(subset) for subset in itertools.combinations(CROSSED, size)]
    everything = sorted(base_names)
    selections.append(','.join(everything))
    selections.append(','.join(n for n in everything if n not in ('postVotes', 'postComments')))
    lines = []
    for settings in SETTINGS:
        for routes in (selections if not settings else SPELLED[:8] + ('pca2,votesShadow,commentsShadow',)):
            assert not any(name in re.split(r'[,\s]+', routes) for name in added_names), routes
            lines.append((settings.get('RUST_API_UPSTREAM', '-'), settings.get('RUST_API_RESOLVER', '-'), routes))
    return lines


WRITER_TIMEOUT_TEMPLATES = (
    ('postVotes', 'postVotes.location.conf.template'),
    ('postComments', 'postComments.location.conf.template'),
)


def verify_writer_timeout_templates(base_dir, new_dir):
    """Verify that only the two writer location templates changed, and that
    their only nginx directive change is proxy_read_timeout 5s -> 9s. Returns
    the exact byte-chunk deltas per writer route so each rendered locations.conf
    can be checked byte-for-byte against that exact delta."""
    base_files = sorted(p.relative_to(base_dir).as_posix() for p in base_dir.rglob('*') if p.is_file())
    new_files = sorted(p.relative_to(new_dir).as_posix() for p in new_dir.rglob('*') if p.is_file())
    if base_files != new_files:
        raise ValueError(f'rust-api template file list changed: {sorted(set(base_files) ^ set(new_files))}')
    allowed_templates = {template for _, template in WRITER_TIMEOUT_TEMPLATES}
    for rel in base_files:
        if rel not in allowed_templates and (base_dir / rel).read_bytes() != (new_dir / rel).read_bytes():
            raise ValueError(f'unexpected template change in {rel}')
    deltas = {}
    for route, template in WRITER_TIMEOUT_TEMPLATES:
        before_text = (base_dir / template).read_text()
        after_text = (new_dir / template).read_text()
        before_directives = [line for line in before_text.splitlines(keepends=True)
                             if line.strip() and not line.lstrip().startswith('#')]
        after_directives = [line for line in after_text.splitlines(keepends=True)
                            if line.strip() and not line.lstrip().startswith('#')]
        directive_ops = [op for op in difflib.SequenceMatcher(None, before_directives, after_directives).get_opcodes()
                         if op[0] != 'equal']
        if directive_ops:
            if len(directive_ops) != 1:
                raise ValueError(f'{template} has unexpected directive changes: {directive_ops}')
            tag, i1, i2, j1, j2 = directive_ops[0]
            if (tag != 'replace'
                    or before_directives[i1:i2] != ['    proxy_read_timeout 5s;\n']
                    or after_directives[j1:j2] != ['    proxy_read_timeout 9s;\n']):
                raise ValueError(
                    f'{template} directive change is not proxy_read_timeout 5s -> 9s: '
                    f'{before_directives[i1:i2]!r} -> {after_directives[j1:j2]!r}'
                )
        before_lines = before_text.splitlines(keepends=True)
        after_lines = after_text.splitlines(keepends=True)
        line_ops = [op for op in difflib.SequenceMatcher(None, before_lines, after_lines).get_opcodes()
                    if op[0] != 'equal']
        if line_ops:
            lo_b = max(0, line_ops[0][1] - 1)
            hi_b = min(len(before_lines), line_ops[-1][2] + 1)
            lo_a = max(0, line_ops[0][3] - 1)
            hi_a = min(len(after_lines), line_ops[-1][4] + 1)
            deltas[route] = [(''.join(before_lines[lo_b:hi_b]).encode(),
                              ''.join(after_lines[lo_a:hi_a]).encode())]
        else:
            deltas[route] = []
    return deltas


def matches_writer_timeout_delta(routes, before, after, writer_deltas):
    tokens = set(re.split(r'[,\s]+', routes))
    selected_writers = [route for route, _ in WRITER_TIMEOUT_TEMPLATES if route in tokens]
    if not selected_writers:
        return False
    expected = before
    for route in selected_writers:
        for old_chunk, new_chunk in writer_deltas[route]:
            if expected.count(old_chunk) != 1:
                return False
            expected = expected.replace(old_chunk, new_chunk, 1)
    return expected == after


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('base')
    parser.add_argument('--without-post-votes', action='store_true',
                        help='compare every selection that leaves the vote writer off')
    parser.add_argument('--without-post-comments', action='store_true')
    parser.add_argument('--image')
    parser.add_argument('--no-new-names', action='store_true', help='require identical route names and diagnostics')
    parser.add_argument('--allow-writer-timeout-change', action='store_true',
                        help='allow only the verified proxy_read_timeout 5s -> 9s change on postVotes/postComments')
    arguments = parser.parse_args()
    added_names = () if arguments.no_new_names else NEW_NAMES
    with tempfile.TemporaryDirectory(prefix='render-unchanged-') as temporary:
        work = Path(temporary)
        os.chmod(work, 0o755)
        base_source = extract(arguments.base, work / 'archive')
        templates_at = '/w' if arguments.image else str(work)
        base_renderer = place(base_source, work, 'base', templates_at)
        new_renderer = place(ROOT / 'file-server/nginx', work, 'new', templates_at)
        writer_deltas = None
        if arguments.allow_writer_timeout_change:
            try:
                writer_deltas = verify_writer_timeout_templates(work / 'base/rust-api', work / 'new/rust-api')
            except ValueError as exc:
                print(f'FAIL: {exc}', file=sys.stderr)
                sys.exit(1)
        base_names, new_names = known_names(base_renderer), known_names(new_renderer)
        assert new_names == base_names | set(added_names), (sorted(new_names - base_names), sorted(base_names - new_names))
        lines = plan(base_names - {'*'}, added_names)
        if arguments.without_post_comments:
            lines = [line for line in lines if 'postComments' not in re.split(r'[,\s]+', line[2])]
            assert lines
        if arguments.without_post_votes:
            lines = [line for line in lines if 'postVotes' not in re.split(r'[,\s]+', line[2])]
            assert lines
        # A tab inside a selection would split the plan's fields: write it
        # as the renderer splits it (a blank), which it treats the same.
        rows = [f'{i}\t{u}\t{r}\t{routes.replace(chr(9), " ").replace(chr(10), " ")}'
                for i, (u, r, routes) in enumerate(lines)]
        (work / 'plan.tsv').write_text('\n'.join(rows) + '\n')
        (work / 'driver.sh').write_text(DRIVER)
        if arguments.image:
            subprocess.run(['docker', 'run', '--rm', '--entrypoint', 'sh', '-v', f'{work}:/w', arguments.image,
                            '/w/driver.sh', '/w'], check=True)
        else:
            subprocess.run(['sh', str(work / 'driver.sh'), str(work)], check=True)
        known = re.compile(r'\(known: [^)]*\)')
        differences, refused, rendered, writer_timeout_changed = [], 0, 0, 0
        for index, (upstream, resolver, routes) in enumerate(lines):
            base, new = work / 'out/base' / str(index), work / 'out/new' / str(index)
            label = json.dumps({'routes': routes, 'upstream': upstream, 'resolver': resolver})
            if (base / 'status').read_text() != (new / 'status').read_text():
                differences.append(f'{label}: exit {(base / "status").read_text().strip()} before, '
                                   f'{(new / "status").read_text().strip()} now')
                continue
            for name in ('upstreams.conf', 'locations.conf'):
                before, after = (base / 'files' / name).read_bytes(), (new / 'files' / name).read_bytes()
                if before != after:
                    if (name == 'locations.conf' and writer_deltas is not None
                            and matches_writer_timeout_delta(routes, before, after, writer_deltas)):
                        writer_timeout_changed += 1
                    else:
                        differences.append(f'{label}: {name} differs ({len(before)} bytes before, {len(after)} now)')
            before_err, after_err = (base / 'stderr').read_bytes(), (new / 'stderr').read_bytes()
            if added_names:
                before_err, after_err = before_err.decode(), after_err.decode()
                listed, old = known.findall(after_err), known.findall(before_err)
                if len(listed) != len(old) or any(set(now[8:-1].split()) != set(was[8:-1].split()) | set(added_names)
                                                  for now, was in zip(listed, old)):
                    differences.append(f'{label}: the known names are not the old ones and {added_names}: {listed} {old}')
                before_err, after_err = known.sub('(known)', before_err), known.sub('(known)', after_err)
            if before_err != after_err:
                differences.append(f'{label}: error output differs: {before_err!r} before, {after_err!r} now')
            if (base / 'stdout').read_bytes() != (new / 'stdout').read_bytes():
                differences.append(f'{label}: standard output differs')
            if (new / 'status').read_text().strip() == '0':
                rendered += 1
            else:
                refused += 1
        if differences:
            print('\n'.join(differences[:40]), file=sys.stderr)
            print(f'FAIL: {len(differences)} of {len(lines)} selections render differently', file=sys.stderr)
            sys.exit(1)
        if writer_deltas is not None:
            identical = len(lines) - writer_timeout_changed
            summary = (f'{identical} non-writer/refused selections match upstreams.conf and locations.conf byte for '
                       f'byte; {writer_timeout_changed} writer-route selections (postVotes/postComments) match '
                       f'upstreams.conf byte for byte and differ in locations.conf solely by the intended '
                       f'proxy_read_timeout 5s -> 9s change')
        else:
            summary = 'both renderers exit alike and write the same upstreams.conf and locations.conf byte for byte'
        print(f'ok render unchanged: {len(lines)} selections without a new name ({rendered} rendered, {refused} '
              f'refused), {len(base_names)} names {arguments.base} knows: {summary}; '
              + (f'known names gained exactly {", ".join(added_names)}' if added_names else 'identical diagnostics')
              + (f' (run in {arguments.image})' if arguments.image else ' (run on this host)'), flush=True)


if __name__ == '__main__':
    main()
