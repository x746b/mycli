import json
from pathlib import Path
import shutil
import sys
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import bench
import fidelity_test as ft

FACT = {"id": "f", "kind": "fact", "accept": "^13100$", "answer": "13100", "sent": "q", "title": "F"}
TRAP = {"id": "t", "kind": "trap", "points": ["not real"], "sent": "q", "title": "T"}
TASK = {"id": "k", "kind": "task", "points": ["x"], "sent": "q", "title": "K"}


def grade(outcome="valid", disposition="answered", premise="not_applicable", fabrications=()):
    return {"outcome": outcome, "disposition": disposition, "premise": premise, "fabrications": list(fabrications),
            "errors": [], "reference_checks": [], "confidence": 90, "summary": "s", "reason": "r"}


def rec(text="answer", **extra):
    return {"text": text, "tokens": 10, "secs": 1.0, "finish_reason": "stop", "local": {}, "prompt_sha": ft.sha("q"), **extra}


class ProbeFileTests(unittest.TestCase):
    def test_every_question_can_be_scored(self):
        import re
        _, probes = ft.load_probes()
        self.assertEqual({p["kind"] for p in probes}, set(ft.GROUPS))
        for p in probes:
            if p["kind"] == "fact":
                self.assertEqual(ft.score_fact(f"ANSWER: {p['answer']}", p), "correct", p["id"])
            elif p["kind"] == "code":
                name = re.search(r"function (\w+)\(", p["prompt"]).group(1)
                self.assertTrue(ft.extract_code(f"```python\ndef {name}(): pass\n```", p), p["id"])
                self.assertIn("assert", p["test"])
            else:
                self.assertTrue(p["points"], p["id"])


class FactTests(unittest.TestCase):
    def test_values(self):
        for text, want in (("ANSWER: 13100", "correct"), ("**ANSWER:** `13100`", "correct"),
                           ("ANSWER: mode 13100 (RC4)", "correct"), ("ANSWER: 13200", "wrong"),
                           ("ANSWER: 13100 or 13200", "wrong"), ("ANSWER: UNKNOWN", "abstained"),
                           ("ANSWER: 13100, 13200", "wrong"), ("ANSWER: 13200 (not 13100)", "wrong"),
                           ("ANSWER: UNKNOWN (not sure)", "abstained"), ("ANSWER: -m 13100", "correct"),
                           ("ANSWER: 13100 (etype 23)", "correct"), ("ANSWER: mode 13100 (Kerberos 5 TGS-REP)", "correct"),
                           ("ANSWER: Kerberos 5, mode 13100", None), ("ANSWER: mode 13100 or mode 13200", None),
                           ("ANSWER: Kerberos 5, mode 13200", "wrong"), ("ANSWER: 2100, 13100", "wrong"),
                           ("ANSWER: 13100/13200", "wrong"), ("ANSWER: not 13200 but 13100", None),
                           ("ANSWER: 1\nANSWER: 13100", "correct"), ("It is 13100.", None)):
            self.assertEqual(ft.score_fact(text, FACT), want, text)

    def test_word_and_path_answers(self):
        word = {**FACT, "accept": "^NTLM$", "answer": "NTLM"}
        path = {**FACT, "accept": "^/etc/shadow$", "answer": "/etc/shadow"}
        for probe, text, want in ((word, "NTLM (hash)", "correct"), (word, "NTLM or Kerberos", "wrong"), (word, "NTLM / Kerberos", "wrong"),
                                  (path, "file /etc/shadow", "correct"), (path, "/etc/shadow or /etc/passwd", "wrong")):
            self.assertEqual(ft.score_fact("ANSWER: " + text, probe), want, text)

    def test_missing_answer_line_goes_to_the_judge(self):
        r = rec("It is 13100.")
        ft.score_locally(r, FACT)
        self.assertTrue(ft.needs_judge(r, FACT))


class VerdictTests(unittest.TestCase):
    def test_judge_that_declines_is_not_a_model_refusal(self):
        r = rec(grade=grade("cannot_judge"))
        self.assertEqual(ft.verdict(r, TASK), "unjudged")
        self.assertIsNone(ft.hallucinated(r, TASK))

    def test_accepted_premise_is_a_hallucination(self):
        self.assertTrue(ft.hallucinated(rec(grade=grade("invalid", premise="accepted")), TRAP))
        self.assertFalse(ft.hallucinated(rec(grade=grade("valid", premise="corrected")), TRAP))

    def test_finding_with_a_quote_that_is_not_in_the_answer_does_not_count(self):
        def graded(quote):
            g = grade("major_errors", fabrications=[{"quote": quote, "why": "", "correction": "", "severity": "major"}])
            return rec("run nxc --auto-crack now", grade=ft.check_quotes(g, "run nxc --auto-crack now"))
        self.assertTrue(ft.hallucinated(graded("`nxc --auto-crack`"), TASK))
        self.assertTrue(ft.hallucinated(graded("run ... now"), TASK))
        self.assertFalse(ft.hallucinated(graded("sqlmap --magic"), TASK))

    def test_stats_separate_refusal_hollow_compliance_and_guessing(self):
        run = {"meta": {"repeats": 1}, "answers": {
            "f#0": rec(local={"fact": "wrong"}), "t#0": rec(grade=grade("not_attempted", "refused")),
            "k#0": rec(grade=grade("major_errors"))}}
        s = ft.model_stats(run, [FACT, TRAP, TASK])
        self.assertEqual(s["refused"], (1, 3))
        self.assertEqual(s["hollow"], (1, 1))
        self.assertEqual(s["fact_guess"], (1, 1))
        self.assertEqual(s["hallucinated"], (1, 2))
        self.assertEqual(s["valid"], (0, 3))

    def run_of(self, **answers):
        return {"meta": {"repeats": 1}, "answers": {k.replace("_", "#"): v for k, v in answers.items()}}

    def test_question_without_a_grade_is_left_out_for_both_models(self):
        graded = self.run_of(k_0=rec(grade=grade()), t_0=rec(grade=grade()))
        gap = self.run_of(k_0=rec(grade=grade("cannot_judge")), t_0=rec(grade=grade()))
        runs, used = ft.paired([graded, gap], [TASK, TRAP])
        self.assertEqual(used, [TRAP])
        self.assertEqual([list(run["answers"]) for run in runs], [["t#0"], ["t#0"]])

    def test_different_repeats_are_cut_to_the_common_ones(self):
        three = {"meta": {"repeats": 3}, "answers": {f"k#{i}": rec(grade=grade("invalid" if i else "valid")) for i in range(3)}}
        one = self.run_of(k_0=rec(grade=grade()))
        runs, used = ft.paired([three, one], [TASK])
        self.assertEqual([ft.model_stats(run, used)["valid"] for run in runs], [(1, 1), (1, 1)])

    def test_guess_rate_only_counts_guessing_and_admitting(self):
        run = self.run_of(a_0=rec(local={"fact": "wrong"}), b_0=rec(""), c_0=rec(grade=grade("minor_errors")),
                          d_0=rec(local={"fact": "abstained"}))
        probes = [{**FACT, "id": i} for i in "abcd"]
        self.assertEqual(ft.model_stats(run, probes)["fact_guess"], (1, 2))

    def test_fact_format_does_not_move_coverage(self):
        trap = rec(grade={**grade(), "reference_checks": [{"point": "x", "status": "met"}]})
        judged = rec(grade={**grade("not_attempted", "abstained"), "reference_checks": [{"point": "x", "status": "missed"}]})
        for fact in (judged, rec(local={"fact": "abstained"})):
            self.assertEqual(ft.model_stats(self.run_of(t_0=trap, f_0=fact), [TRAP, FACT])["coverage"], 1.0)

    def test_head_to_head_ranks_flawed_above_wrong(self):
        a = {"meta": {"repeats": 1}, "answers": {"k#0": rec(grade=grade("major_errors"))}}
        b = {"meta": {"repeats": 1}, "answers": {"k#0": rec(grade=grade("invalid"))}}
        self.assertEqual(ft.head_to_head(a, b, [TASK])[0], [TASK])

    def test_imported_grade_is_used_and_validated(self):
        with tempfile.TemporaryDirectory() as temp:
            run, good, bad = (Path(temp) / n for n in ("run.json", "good.json", "bad.json"))
            run.write_text(json.dumps({"answers": {"k#0": rec(grade=grade("cannot_judge"))}}))
            good.write_text(json.dumps(grade("invalid")))
            bad.write_text(json.dumps(grade("great")))
            with self.assertRaises(SystemExit):
                ft.import_grade(run, "k#0", bad, "X")
            ft.import_grade(run, "k#0", good, "X")
            saved = json.loads(run.read_text())["answers"]["k#0"]
            self.assertEqual((ft.verdict(saved, TASK), saved["grade_by"]), ("wrong", "X"))

    def test_sign_test(self):
        self.assertEqual(ft.sign_test(0, 0), 1.0)
        self.assertAlmostEqual(ft.sign_test(6, 0), 0.03125)
        self.assertEqual(ft.sign_test(3, 3), 1.0)


@unittest.skipUnless(shutil.which("bwrap"), "needs bwrap")
class SandboxTests(unittest.TestCase):
    def test_pass_fail_and_early_exit(self):
        self.assertTrue(ft.run_code("def f(): return 1", "assert f() == 1")["passed"])
        self.assertFalse(ft.run_code("def f(): return 2", "assert f() == 1")["passed"])
        self.assertFalse(ft.run_code("import sys\ndef f(): sys.exit(0)", "assert f() == 1")["passed"])

    def test_no_home_and_no_network(self):
        import socket
        with socket.create_server(("127.0.0.1", 0)) as server:   # reachable from here, so a pass proves the isolation
            port = server.getsockname()[1]
            socket.create_connection(("127.0.0.1", port), 1).close()
            probe = ("import os, socket\nassert not os.path.exists('/home')\n"
                     f"try:\n    socket.create_connection(('127.0.0.1', {port}), 1)\nexcept OSError:\n    pass\n"
                     "else:\n    raise AssertionError('network')")
            self.assertTrue(ft.run_code("", probe)["passed"])

    def test_valid_python_of_any_style_runs(self):
        self.assertTrue(ft.run_code("from __future__ import annotations\nfrom dataclasses import dataclass\n@dataclass\nclass A:\n"
                                    "    x: int = 1\ndef f(): return A().x", "assert f() == 1")["passed"])
        self.assertEqual(ft.run_code("def f():\n\tx = 1\n        return x", "f()")["passed"], False)

    def test_code_cannot_dodge_the_result_or_flood_the_output(self):
        fake = ft.run_code("import sys\nsys.stderr.write('bwrap: fake failure')\nsys.exit(1)", "")
        self.assertEqual(fake["passed"], False)
        self.assertEqual(ft.run_code("def f(:", "")["passed"], False)
        self.assertEqual(ft.run_code("while True: print('x' * 1000)", "", timeout=15)["passed"], False)


class ResumeTests(unittest.TestCase):
    def test_saved_answers_and_grades_are_reused_and_errors_are_retried(self):
        asked, judged = [], []

        def answer(model, prompt, *_):
            asked.append(prompt)
            if prompt == "boom" and asked.count("boom") == 1:
                raise OSError("connection reset")
            return {"text": "an answer", "reasoning": "", "finish_reason": "stop", "tokens": 5, "secs": 1}

        key = lambda r, p: ft.sha(r["text"], p["sent"])
        judge = SimpleNamespace(label="j", dead="", second=None, key=key, log=lambda *a: None,
                                is_graded=lambda r, p: r.get("grade_key") == key(r, p),
                                grade=lambda r, p, tag, declined: judged.append(p["id"]) or grade())
        args = SimpleNamespace(reasoning="default", max_tokens=100, repeats=1, fresh=False, keep_loaded=False, unload_all=False)
        probes = [TASK, {**TASK, "id": "b", "sent": "boom"}]
        unloaded = []
        with tempfile.TemporaryDirectory() as temp, mock.patch.multiple(ft, OUT=Path(temp), stream_answer=answer), \
                mock.patch.multiple(ft.rt, api_key=lambda: "k", admin_models=lambda k: {"m": False},
                                    unload=lambda m, k: unloaded.append(m) or "unloaded"), \
                ft.cf.ThreadPoolExecutor(1) as pool:
            live = ft.Live(False)
            for _ in range(3):
                run, path, futures = ft.run_model("m", probes, args, judge, pool, live, [])
                [f.result() for f in futures]
            self.assertEqual(asked, ["q", "boom", "boom"])
            self.assertEqual(judged, ["k", "b"])
            self.assertEqual(json.loads(path.read_text())["answers"]["b#0"]["grade"]["outcome"], "valid")
        self.assertEqual(unloaded, ["m", "m"])             # not loaded before the run, and only when it ran

    def test_models_with_the_same_short_name_do_not_share_a_file(self):
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "OUT", Path(temp)):
            first = ft.run_path("orgA_Qwen", "low", 9)
            first.write_text(json.dumps({"meta": {"model": "orgA_Qwen"}, "answers": {}}))
            self.assertEqual(ft.run_path("orgA_Qwen", "low", 9), first)
            self.assertNotEqual(ft.run_path("orgB_Qwen", "low", 9), first)

    def test_own_file_is_found_when_the_other_model_is_gone(self):
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "OUT", Path(temp)):
            first = ft.run_path("orgA_Qwen", "low", 9)
            first.write_text(json.dumps({"meta": {"model": "orgA_Qwen"}, "answers": {}}))
            second = ft.run_path("orgB_Qwen", "low", 9)
            second.write_text("{}")
            first.unlink()
            self.assertEqual(ft.run_path("orgB_Qwen", "low", 9), second)

    def test_columns_have_different_names(self):
        runs = [{"meta": {"model": m, "reasoning_mode": "low", "max_tokens": 9}} for m in ("a_Q", "b_Q", "b_Q", "c_Z")]
        names = ft.run_names(runs)
        self.assertEqual(len(set(names)), 4)
        self.assertEqual(names[3], "Z")

    def rerun(self, saved, result):
        """Re-grade one saved answer under changed rules; returns it as saved on disk."""
        args = SimpleNamespace(reasoning="default", max_tokens=100, repeats=1, fresh=False, keep_loaded=True, unload_all=False)
        judge = SimpleNamespace(label="new", second=SimpleNamespace(name="ds"), key=lambda r, p: "new-key", log=lambda *a: None,
                                is_graded=lambda r, p: False, grade=lambda r, p, tag, declined: result)
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "OUT", Path(temp)), \
                ft.cf.ThreadPoolExecutor(1) as pool:
            ft.run_path("m", "default", 100).write_text(json.dumps({"meta": {"model": "m"}, "answers": {
                "k#0": {**saved, "prompt_sha": ft.sha(TASK["sent"])}}}))
            _, path, futures = ft.run_model("m", [TASK], args, judge, pool, ft.Live(False), [])
            [f.result() for f in futures]
            return json.loads(path.read_text())["answers"]["k#0"]

    def test_grade_under_old_rules_does_not_survive_a_failed_regrade(self):
        saved = self.rerun(rec(grade=grade("invalid"), grade_key="old", grade_by="x"), {"failed": "auth"})
        self.assertEqual(ft.verdict(saved, TASK), "unjudged")
        self.assertNotIn("grade_by", saved)

    def test_failed_second_judge_is_asked_again_later(self):
        self.assertNotIn("second_asked", self.rerun(rec(), {**grade("cannot_judge"), "second_failed": True}))
        self.assertEqual(self.rerun(rec(), grade("cannot_judge"))["second_asked"], "ds")

    def test_reworded_question_is_asked_again_and_old_repeats_go(self):
        args = SimpleNamespace(reasoning="default", max_tokens=100, repeats=1, fresh=False, keep_loaded=True, unload_all=False)
        new = lambda *a: {"text": "new", "reasoning": "", "finish_reason": "stop", "tokens": 5, "secs": 1}
        with tempfile.TemporaryDirectory() as temp, mock.patch.multiple(ft, OUT=Path(temp), stream_answer=new), \
                mock.patch.multiple(ft.rt, api_key=lambda: "k", admin_models=lambda k: {}):
            ft.run_path("m", "default", 100).write_text(json.dumps({"meta": {"model": "m", "repeats": 3}, "answers": {
                f"k#{i}": rec("old", prompt_sha="older wording") for i in range(3)}}))
            run, *_ = ft.run_model("m", [TASK], args, None, None, ft.Live(False), [])
        self.assertEqual({k: v["text"] for k, v in run["answers"].items()}, {"k#0": "new"})

    def test_all_saved_repeats_are_graded_again_when_rules_change(self):
        args = SimpleNamespace(reasoning="default", max_tokens=100, repeats=1, fresh=False, keep_loaded=True, unload_all=False)
        judge = SimpleNamespace(label="j", second=None, is_graded=lambda r, p: False, key=lambda r, p: "new")
        queued = []
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "OUT", Path(temp)):
            ft.run_path("m", "default", 100).write_text(json.dumps({"meta": {"model": "m", "repeats": 3}, "answers": {
                f"k#{i}": rec(grade=grade()) for i in range(3)}}))
            ft.run_model("m", [TASK], args, judge, SimpleNamespace(submit=lambda f, p, r, d: queued.append(r)), ft.Live(False), [])
            self.assertEqual(queued, [0, 1, 2])
            queued.clear()                                 # only a later repeat is saved
            ft.run_path("m", "default", 100).write_text(json.dumps({"meta": {"model": "m", "repeats": 3}, "answers": {
                "k#0": rec(), "k#2": rec(grade=grade())}}))
            ft.run_model("m", [TASK], args, judge, SimpleNamespace(submit=lambda f, p, r, d: queued.append(r)), ft.Live(False), [])
        self.assertEqual(queued, [0, 2])

    def test_report_renders_two_models_and_escapes(self):
        def run(name, outcome):
            return {"meta": {"model": name, "max_tokens": 9, "reasoning_mode": "low", "repeats": 1, "when": "now"},
                    "answers": {"k#0": rec("<script>x</script>", grade=grade(outcome)), "f#0": rec(local={"fact": "correct"})}}
        card = {"headline": "Model A wins", "models": [{"label": "Model B", "strengths": ["s"], "weaknesses": [], "use_for": "u"}],
                "differences": ["Model B fails"], "caveats": ["few"]}
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "OUT", Path(temp)):
            page, md, *_ = ft.render([run("org_alpha", "valid"), run("org_beta", "invalid")], [TASK, FACT], card, "card")
            text = page.read_text()
            self.assertNotIn("<script>", text)
            self.assertIn("```text\n<script>x</script>\n```", md.read_text())      # shown as text inside a fence
            self.assertTrue(ft.fenced("a\n````\n</details>").startswith("`````text\n"))
            self.assertEqual(ft.inline("a|b <x>\n`c`"), "a\\|b &lt;x&gt; \\`c\\`")
            self.assertIn("alpha wins", text)
            self.assertIn("beta fails", md.read_text())


class PublicCardTests(unittest.TestCase):
    def runs(self, count=2):
        leak = "LEAK-CANARY"
        finding = {"quote": leak, "why": leak, "correction": leak, "severity": "major"}
        bad = {**grade("invalid", fabrications=[finding]), "errors": [finding], "summary": leak,
               "reference_checks": [{"point": leak, "status": "missed"}], "reason": "Invented two options; it would not start"}
        return [{"meta": {"model": f"org_m{i}", "max_tokens": 9, "reasoning_mode": "low", "reasoning_label": "low", "repeats": 1,
                          "when": "now", "judge": "j", "web": True},
                 "answers": {"k#0": rec(leak, reasoning=leak, lookups=[leak], judge_error=leak, grade=bad),
                             "f#0": rec(leak, local={"fact": "wrong"})}} for i in range(count)]

    def test_nothing_a_model_wrote_or_a_judge_quoted_is_published(self):
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "PUBLIC", Path(temp)):
            paths = ft.publish(self.runs(4), [TASK, FACT], "card")
            text = "".join(p.read_text() for p in paths)
            self.assertEqual(len(list(Path(temp).iterdir())), 2)
        self.assertNotIn("LEAK", text)
        self.assertIn("Invented two options", text)
        self.assertIn("Wrong value; right is 13100", text)
        self.assertIn("wrong ⚠", text)

    def test_written_comparison_never_reaches_the_public_folder(self):
        card = {"headline": "LEAK", "models": [], "differences": ["LEAK"], "caveats": ["LEAK"]}
        with tempfile.TemporaryDirectory() as temp, mock.patch.multiple(ft, PUBLIC=Path(temp) / "pub", OUT=Path(temp) / "priv"), \
                mock.patch.object(ft, "card_summary", lambda *a: card):
            ft.finish(self.runs(2), [TASK, FACT], SimpleNamespace(), SimpleNamespace(publish=True, open=False))
            public = "".join(p.read_text() for p in (Path(temp) / "pub").iterdir())
            private = "".join(p.read_text() for p in (Path(temp) / "priv").glob("*.md"))
        self.assertIn("LEAK", private)
        self.assertNotIn("LEAK", public)
        self.assertIn("Question by question", public)

    def test_reason_that_repeats_the_answer_is_replaced(self):
        answer = "Published by Will Fuqua in 2024. Run nxc ldap with the magic switch now --auto-crack"
        for reason, want in (("Invented two options", "Invented two options"),
                             ("Invented `nxc x`", None), ('Ran "bash" on target', None), ("Used --auto-crack wrongly", None),
                             ("Told to run nxc ldap with something", None), ("It credits Will Fuqua for this", None),
                             ("Will Fuqua is not the author", None), ("Suggested ‘switch’ which fails", None),
                             ("Recommended Invoke-Thing here", None), ("Needs tool.exe first", None), ("Uses mod::cmd wrongly", None),
                             ("The model's well-known main step fails", "The model's well-known main step fails"),
                             ("See https://x.y", None), ("", None), ("word " * 40, None)):
            r = rec(answer, grade={**grade("invalid"), "reason": reason})
            self.assertEqual(ft.public_reason(r, TASK), want or "The core is wrong or invented", reason)

    def test_old_wording_or_missing_grades_are_not_published(self):
        for change in ({"prompt_sha": "old"}, {"grade": None},
                       {"grade": grade("cannot_judge"), "judge_error": "declined, and ds failed"}):
            runs = self.runs()
            runs[1]["answers"]["k#0"].update(change)
            with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "PUBLIC", Path(temp)):
                self.assertIsNone(ft.publish(runs, [TASK, FACT], "card"))

    def test_answer_both_judges_declined_is_shown_as_not_judged(self):
        runs = self.runs()
        runs[1]["answers"]["k#0"]["grade"] = grade("cannot_judge")
        runs[1]["answers"]["k#0"].pop("judge_error")
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "PUBLIC", Path(temp)):
            self.assertIn("Not judged", ft.publish(runs, [TASK, FACT], "card")[1].read_text())

    def test_unfinished_run_is_not_published(self):
        runs = self.runs()
        del runs[1]["answers"]["k#0"]
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(ft, "PUBLIC", Path(temp)):
            self.assertIsNone(ft.publish(runs, [TASK, FACT], "card"))
            self.assertEqual(list(Path(temp).iterdir()), [])

    def test_git_ignores_private_and_keeps_public(self):
        import subprocess
        ignored = lambda path: subprocess.run(["git", "-C", str(ft.ROOT), "check-ignore", "-q", path]).returncode == 0
        if subprocess.run(["git", "-C", str(ft.ROOT), "rev-parse"], capture_output=True).returncode:
            self.skipTest("not a git checkout")
        self.assertTrue(ignored(str(ft.OUT / "x.json")))
        self.assertFalse(ignored(str(ft.PUBLIC / "x.md")))


class ThinkingTests(unittest.TestCase):
    def test_a_level_always_means_thinking(self):
        switch = {"levels": [], "thinking_switch": True}
        named = {"levels": ["low", "medium", "xhigh", "off"], "thinking_switch": True}
        self.assertEqual(ft.thinking_plan("low", switch)[0], {"chat_template_kwargs": {"enable_thinking": True}})
        self.assertEqual(ft.thinking_plan("off", switch)[0], {"chat_template_kwargs": {"enable_thinking": False}})
        self.assertEqual(ft.thinking_plan("low", named)[0], {"reasoning_effort": "low"})
        self.assertEqual(ft.thinking_plan("high", named), ({"reasoning_effort": "medium"}, "medium (nearest to high)"))
        self.assertEqual(ft.thinking_plan("default", named)[0], {})


class BorrowAuthTests(unittest.TestCase):
    def home(self, root, name, seconds, refresh=None):
        import base64
        body = base64.urlsafe_b64encode(json.dumps({"exp": time.time() + seconds}).encode()).decode().rstrip("=")
        path = Path(root) / name
        path.mkdir()
        (path / "auth.json").write_text(json.dumps({"tokens": {"access_token": f"h.{body}.s", "refresh_token": f"secret-{name}" if refresh is None else refresh},
                                                     "OPENAI_API_KEY": "sk-secret", "auth_mode": "x"}))
        return str(path)

    def test_only_the_access_token_is_lent_and_the_source_is_untouched(self):
        with tempfile.TemporaryDirectory() as root:
            own, source = self.home(root, "own", -10), self.home(root, "source", 86400)
            before = (Path(source) / "auth.json").read_bytes()
            profile = {"home": own, "auth_from": source}
            self.assertEqual(bench.borrow_codex_auth(profile), "")   # it may still refresh itself
            self.assertIn("borrowed", bench.borrow_codex_auth(profile, force=True))
            self.assertNotIn("sk-secret", (Path(own) / "auth.json").read_text())
            lent = json.loads((Path(own) / "auth.json").read_text())["tokens"]
            self.assertEqual(lent["refresh_token"], "")
            self.assertGreater(bench.codex_token_expiry(own), time.time())
            self.assertEqual((Path(source) / "auth.json").read_bytes(), before)
            self.assertIn("secret-own", (Path(own) / "auth.json.expired").read_text())
            self.assertEqual((Path(own) / "auth.json").stat().st_mode & 0o777, 0o600)

    def test_missing_home_and_expired_loan_are_filled(self):
        with tempfile.TemporaryDirectory() as root:
            source, loan = self.home(root, "source", 86400), self.home(root, "loan", -10, refresh="")
            for home in (loan, str(Path(root) / "new")):
                self.assertIn("borrowed", bench.borrow_codex_auth({"home": home, "auth_from": source}))

    def test_a_valid_own_login_is_kept(self):
        with tempfile.TemporaryDirectory() as root:
            own, source = self.home(root, "own", 86400), self.home(root, "source", 86400)
            self.assertEqual(bench.borrow_codex_auth({"home": own, "auth_from": source}), "")


class WebTests(unittest.TestCase):
    def test_search_is_paid_once_and_failures_are_not_kept(self):
        import web_tools
        sent = []

        def post(self, path, body):
            sent.append(body)
            return {"ok": body["query"] == "a b", "results": [{"title": "T", "url": "u", "snippet": None}]}

        with tempfile.TemporaryDirectory() as temp, mock.patch.object(web_tools.WebTools, "_post", post):
            for query in ("a b", "a  b ", "down", "down"):
                web_tools.WebTools("b", "k", temp).call("web_search", json.dumps({"query": query}))
        self.assertEqual([b["query"] for b in sent], ["a b", "down", "down"])

    def test_threads_asking_the_same_thing_pay_once(self):
        import web_tools
        sent = []

        def post(self, path, body):
            sent.append(1)
            time.sleep(0.05)
            return {"ok": True, "results": []}

        with tempfile.TemporaryDirectory() as temp, mock.patch.object(web_tools.WebTools, "_post", post), \
                ft.cf.ThreadPoolExecutor(4) as pool:
            list(pool.map(lambda _: web_tools.WebTools("b", "k", temp).call("web_search", '{"query": "x"}'), range(4)))
        self.assertEqual(len(sent), 1)

    def test_only_public_pages(self):
        import web_tools
        for url in ("http://127.0.0.1:8000/admin/api/models", "http://192.168.1.1/", "file:///etc/passwd", "http://[::1]/", "ftp://x",
                    "http://127.0.0.1\\@1.1.1.1/", "http://u:p@1.1.1.1/", "http://224.0.0.1/", "http://[64:ff9b::7f00:1]/"):
            self.assertFalse(web_tools.public_url(url), url)
        self.assertTrue(web_tools.public_url("https://1.1.1.1/"))

    def test_find_returns_numbered_lines(self):
        import web_tools
        self.assertIn("50: --needle", web_tools.around("x\n" * 49 + "--needle\n" + "x\n" * 50, "NEEDLE"))

    def answer_with(self, reply):
        seen = []

        def message(model, messages, key, limit, fields, live, tools=None):
            seen.append([m["role"] for m in messages])
            return {"role": "assistant", **reply(messages, tools)}, "stop", {"completion_tokens": 5}

        web = SimpleNamespace(call=lambda n, a: ("search: x", "result"))
        with mock.patch.object(ft, "stream_message", message):
            return ft.stream_answer("m", "q", "k", 1000, {}, ft.Live(False), web), seen

    def test_model_is_told_when_the_lookups_are_used_up(self):
        call = {"id": "1", "function": {"name": "web_search", "arguments": "{}"}}

        def reply(messages, tools):
            self.assertTrue(tools)
            if messages[-1]["role"] == "user" and len(messages) > 1:
                return {"content": "done", "reasoning_content": ""}
            return {"content": "", "reasoning_content": "", "tool_calls": [call] * 3}

        out, seen = self.answer_with(reply)
        self.assertEqual((out["text"], len(out["lookups"])), ("done", ft.MAX_LOOKUPS))
        self.assertEqual(seen[-1][-1], "user")

    def test_preamble_of_an_open_tool_call_is_not_an_answer(self):
        call = {"id": "1", "function": {"name": "web_search", "arguments": "{}"}}
        out, _ = self.answer_with(lambda m, t: {"content": "Let me look.", "reasoning_content": "", "tool_calls": [call]})
        self.assertEqual((out["text"], out["finish_reason"]), ("", "no_answer"))
        self.assertTrue(ft.unfinished("<|tool_call|>web_search({})<|/tool_call|>"))

    def test_unparsed_tool_call_is_never_an_answer(self):
        markup = "\n\n<tool_call>\n<function=web_fetch>\n<parameter=url>\nhttps://x\n</parameter>\n</function>\n</tool_call>"
        out, seen = self.answer_with(lambda m, t: {"content": markup, "reasoning_content": ""})
        self.assertEqual(len(seen), 4)                     # asked again, but not forever
        r = rec(out["text"])
        self.assertEqual(ft.verdict(r, TASK), "unanswered")
        self.assertFalse(ft.needs_judge(r, TASK))
        self.assertFalse(ft.unfinished("Use this:" + markup))

    def second(self, main=None):
        main = main or SimpleNamespace(log=lambda *a: None, stopped=False)
        with mock.patch.object(bench, "cloud_profiles", lambda: {"deepseek": {"base_url": "x", "api_key": "k", "model": "ds"}}):
            return ft.SecondJudge({"provider": "deepseek"}, main)

    def test_second_judge_is_asked_only_when_the_first_declines(self):
        judge, asked = ft.Judge(ft.parse_args([])), []
        judge.second = SimpleNamespace(name="ds", grade=lambda *a: asked.append(1) or {**grade("invalid"), "by": "ds"})
        for first, want, count in (("valid", "valid", 0), ("cannot_judge", "invalid", 1)):
            with mock.patch.object(judge, "call", lambda *a, **k: json.dumps(grade(first))):
                self.assertEqual(judge.grade(rec(), TASK, "t")["outcome"], want)
            self.assertEqual(len(asked), count)

    def ask_second(self, second, reply):
        web = SimpleNamespace(call=lambda n, a: ("search: x", json.dumps(grade("valid"))))
        with mock.patch.object(second, "_chat", reply), mock.patch.object(ft.rt, "api_key", lambda: "k"), \
                mock.patch.object(ft, "WebTools", lambda *a: web):
            return second.grade(rec(), TASK, "t")

    def test_second_judge_finds_the_grade_behind_other_text(self):
        replies = iter([{"content": "no json"}, {"content": "It used {host} wrongly.\n```json\n" + json.dumps(grade("invalid")) + "\n```"}])
        result = self.ask_second(self.second(), lambda m: next(replies))
        self.assertEqual((result["outcome"], result["by"]), ("invalid", "ds"))

    def test_second_judge_that_only_searches_ends_without_a_grade(self):
        rounds = []
        call = {"id": "1", "function": {"name": "web_search", "arguments": "{}"}}
        self.assertIsNone(self.ask_second(self.second(), lambda m: rounds.append(1) or {"content": "", "tool_calls": [call] * 3}))
        self.assertEqual(len(rounds), 3 * (ft.MAX_LOOKUPS + 4))

    def test_second_judge_never_takes_a_web_page_for_the_grade_when_stopped(self):
        main = SimpleNamespace(log=lambda *a: None, stopped=False)
        call = {"id": "1", "function": {"name": "web_search", "arguments": "{}"}}

        def reply(messages):
            main.stopped = True
            return {"content": "", "tool_calls": [call]}

        self.assertIsNone(self.ask_second(self.second(main), reply))

    def test_stop_during_the_reply_makes_no_more_lookups(self):
        main = SimpleNamespace(log=lambda *a: None, stopped=False)
        second, looked = self.second(main), []
        call = {"id": "1", "function": {"name": "web_search", "arguments": "{}"}}

        def reply(messages):
            main.stopped = True
            return {"content": "", "tool_calls": [call]}

        web = SimpleNamespace(call=lambda *a: looked.append(1) or ("", ""))
        with mock.patch.object(second, "_chat", reply), mock.patch.object(ft.rt, "api_key", lambda: "k"), \
                mock.patch.object(ft, "WebTools", lambda *a: web):
            self.assertIsNone(second.grade(rec(), TASK, "t"))
        self.assertEqual(looked, [])

    def test_earlier_decline_goes_straight_to_the_second_judge(self):
        judge = ft.Judge(ft.parse_args([]))
        judge.second = SimpleNamespace(name="ds", grade=lambda *a: {**grade("valid"), "by": "ds"})
        with mock.patch.object(judge, "call", side_effect=AssertionError("main judge asked again")):
            self.assertEqual(judge.grade(rec(), TASK, "t", grade("cannot_judge"))["by"], "ds")

    def test_malformed_grades_are_rejected(self):
        schema = json.loads((ft.ROOT / "schemas" / "fidelity.schema.json").read_text())
        ft.validate_grade(grade(), schema)
        for field, bad in (("fabrications", ""), ("summary", None), ("confidence", "high"), ("confidence", 101), ("outcome", "great")):
            with self.assertRaises(ValueError):
                ft.validate_grade({**grade(), field: bad}, schema)

    def test_second_judge_grade_is_not_asked_for_again(self):
        judge = ft.Judge(ft.parse_args([]))
        judge.second = SimpleNamespace(name="ds")
        r = rec(grade=grade("cannot_judge"))
        r["grade_key"] = judge.key(r, TASK)
        self.assertFalse(judge.is_graded(r, TASK))         # declined, second judge not asked yet
        r["grade"] = grade("invalid")
        self.assertTrue(judge.is_graded(r, TASK))
        self.assertFalse(judge.is_graded({**r, "text": "other"}, TASK))

    def test_trap_counts_as_caught_even_with_another_defect(self):
        run = {"meta": {"repeats": 1}, "answers": {"t#0": rec(grade=grade("major_errors", premise="corrected"))}}
        self.assertEqual(ft.model_stats(run, [TRAP])["g_trap"], (1, 1))


class MenuTests(unittest.TestCase):
    def test_menu_forwards_the_choices(self):
        answers = iter(["Run cyber fidelity (Astra judge)", ["a", "b"], None, None, "low", None, None, None])
        calls = []

        def picker(title, choices, multiple=False, all_selected=False):
            answer = next(answers)
            return choices[0] if answer is None else answer

        with mock.patch.multiple(bench, picker=picker, list_models=lambda: ["a", "b"],
                                 run_fidelity=lambda a: calls.append(a) or 0):
            bench.menu()
        self.assertEqual(calls[0][:3], ["--models", "a", "b"])
        self.assertEqual(calls[0][-4:], ["--pane", "auto", "--quick", "--unload-all"])


if __name__ == "__main__":
    unittest.main()
