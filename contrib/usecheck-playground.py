#!/usr/bin/env python3
# Checks port's USE helper (src/backend/usecheck.rs) against emerge itself, with real Portage on a
# throwaway system (Portage's ResolverPlayground): the packages the helper says --newuse /
# --changed-use rebuild must be exactly the ones `emerge -uDN @world` merges. Needs a Portage
# source checkout; runs anywhere (no Gentoo system needed):
#
#   git clone --depth 1 --branch portage-3.0.83 https://github.com/gentoo/portage.git /tmp/portage
#   cp -r /tmp/portage/lib/portage/tests/.gnupg /tmp/portage-gpg && chmod 700 /tmp/portage-gpg
#   cd /tmp/portage && PORTAGE_GNUPGHOME=/tmp/portage-gpg PATH=/tmp/portage/bin:$PATH \
#       PYTHONPATH=lib python3 /path/to/port/contrib/usecheck-playground.py /path/to/port/src/backend/usecheck.rs
#
# (The playground wants `gtar` and `zstd` on PATH; a symlink to tar and any zstd do.)
import contextlib
import io
import re
import sys
import types

import portage
from portage.tests.resolver.ResolverPlayground import ResolverPlayground

KW = {"EAPI": "8", "KEYWORDS": "x86"}
ebuilds = {
    # a profile-masked flag that is on by default: emerge ignores it, so must the helper
    "dev-lang/python-exec-2.4.10": dict(KW, IUSE="+python_targets_python3_13 +python_targets_python3_14t"),
    "app-misc/foo-1": dict(KW, IUSE="+bar baz"),  # default flipped: +bar -baz
    "app-misc/qux-1": dict(KW, IUSE="baz"),  # package.use turns baz on
    "app-misc/newiuse-1": dict(KW, IUSE="a b"),  # IUSE grew (--newuse only)
    "app-misc/same-1": dict(KW, IUSE="+a"),
    "app-misc/testflag-1": dict(KW, IUSE="test"),
}
installed = {
    "dev-lang/python-exec-2.4.10": dict(KW, IUSE=ebuilds["dev-lang/python-exec-2.4.10"]["IUSE"], USE="python_targets_python3_13"),
    "app-misc/foo-1": dict(KW, IUSE="+bar baz", USE="baz"),
    "app-misc/qux-1": dict(KW, IUSE="baz", USE=""),
    "app-misc/newiuse-1": dict(KW, IUSE="a", USE=""),
    "app-misc/same-1": dict(KW, IUSE="+a", USE="a"),
    "app-misc/testflag-1": dict(KW, IUSE="test", USE=""),
    "app-misc/gone-1": dict(KW, IUSE="", USE=""),  # no longer in any repository
}

pg = ResolverPlayground(
    ebuilds=ebuilds,
    installed=installed,
    world=[k.rsplit("-", 1)[0] for k in installed],
    profile={"use.mask": ("python_targets_python3_14t",)},
    user_config={"package.use": ("app-misc/qux baz",)},
)
failed = False
try:
    script = re.search(r'const SCRIPT: &str = r#"(.*?)"#;', open(sys.argv[1]).read(), re.S).group(1)
    portage.settings = pg.settings
    portage.db = pg.trees
    for mode, opts in (("newuse", {"--newuse": True}), ("changed-use", {"--reinstall": "changed-use"})):
        want = sorted(pg.run(["@world"], dict(opts, **{"--update": True, "--deep": True})).mergelist)
        for jobs in ("1", "3"):
            sys.argv = ["-c", mode, jobs]
            out = io.StringIO()
            # its own __main__, so that the forked workers find `check` and nothing here is overwritten
            main, sys.modules["__main__"] = sys.modules["__main__"], types.ModuleType("__main__")
            try:
                with contextlib.redirect_stdout(out):
                    exec(compile(script, "<usecheck>", "exec"), sys.modules["__main__"].__dict__)
            finally:
                sys.modules["__main__"] = main
            got = sorted(line.split("\t")[0] for line in out.getvalue().splitlines() if "\t" in line and not line.startswith("FAILED"))
            ok = got == want and "FAILED" not in out.getvalue()
            failed |= not ok
            print(f"{'ok ' if ok else 'BAD'} {mode:<11} jobs={jobs}  emerge: {want}  helper: {got}")
            if not ok:
                print(out.getvalue())
finally:
    pg.cleanup()
sys.exit(1 if failed else 0)
