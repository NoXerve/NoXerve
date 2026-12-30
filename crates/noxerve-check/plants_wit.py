"""The bug that plants.py plants in the published WIT versions, with the
check that must find it. It edits the text of noxerve:platform@0.1.0, level
1, as .github/wit-frozen.sh reads it, and the check must name that file
(docs/packages.md, "API levels")."""

PUBLISHED = "wit/noxerve.wit"

PLANTS = {
    "published-wit-edited": [
        (
            ".github/wit-frozen.sh",
            '  cp "$path" "$text"\n',
            '  cp "$path" "$text"\n'
            '  if [ "${NOXERVE_PLANTED:-}" = published-wit-edited ] && [ "$path" = '
            + PUBLISHED
            + ' ]; then\n'
            "    echo '/// A comment added in place.' >> \"$text\"\n"
            "  fi\n",
        ),
    ],
}

CHECKS = {
    "published-wit-edited": "sh .github/wit-frozen.sh HEAD 2>&1 "
    f"| grep -F '::error::{PUBLISHED} holds noxerve:platform@0.1.0, published with'",
}
