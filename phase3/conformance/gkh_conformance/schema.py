"""Minimal, dependency-free JSON Schema (draft 2020-12 subset) validator.

Only the keywords used by the Phase 3 schemas are implemented: type, const,
enum, required, properties, additionalProperties, propertyNames, items,
minItems/maxItems/uniqueItems, minLength, pattern, minimum/maximum, oneOf,
anyOf, allOf, not, $ref and $defs. Unknown keywords are ignored (the Phase 3
schemas do not rely on them for validation).

The validator never imports jsonschema; it runs under the system Python 3.9+
as required by `phase3/conformance/run_conformance.py`.
"""

from __future__ import annotations

import json
import re
from typing import Any, Dict, List, Optional, Tuple


class SchemaError(Exception):
    """Raised when a schema document itself cannot be resolved."""


def load_schema(path: str) -> Dict[str, Any]:
    with open(path, "r", encoding="utf-8") as fh:
        return json.load(fh)


def _type_name(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    return type(value).__name__


def _is_type(value: Any, expected: str) -> bool:
    if expected == "null":
        return value is None
    if expected == "boolean":
        return isinstance(value, bool)
    if expected == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if expected == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if expected == "string":
        return isinstance(value, str)
    if expected == "array":
        return isinstance(value, list)
    if expected == "object":
        return isinstance(value, dict)
    return False


def _json_equal(a: Any, b: Any) -> bool:
    if isinstance(a, bool) or isinstance(b, bool):
        return type(a) is type(b) and a == b
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return a == b
    return a == b


class Validator:
    def __init__(self, root: Dict[str, Any]):
        self.root = root

    def _resolve(self, ref: str) -> Dict[str, Any]:
        if not ref.startswith("#/"):
            raise SchemaError("unsupported external $ref: %r" % ref)
        node: Any = self.root
        for raw in ref[2:].split("/"):
            key = raw.replace("~1", "/").replace("~0", "~")
            if not isinstance(node, dict) or key not in node:
                raise SchemaError("unresolvable $ref: %r" % ref)
            node = node[key]
        if not isinstance(node, dict):
            raise SchemaError("$ref target is not a schema: %r" % ref)
        return node

    def validate(self, value: Any, schema: Optional[Dict[str, Any]] = None,
                 path: str = "$") -> List[str]:
        if schema is None:
            schema = self.root
        errors: List[str] = []
        self._validate(value, schema, path, errors)
        return errors

    def _validate(self, value: Any, schema: Any, path: str,
                  errors: List[str]) -> None:
        if schema is True:
            return
        if schema is False:
            errors.append("%s: value is not allowed" % path)
            return
        if not isinstance(schema, dict):
            raise SchemaError("schema node at %s is not an object" % path)

        if "$ref" in schema:
            self._validate(value, self._resolve(schema["$ref"]), path, errors)
            # Draft 2020-12 allows sibling keywords; apply the rest too.
            rest = {k: v for k, v in schema.items() if k != "$ref"}
            if rest:
                self._validate(value, rest, path, errors)
            return

        if "const" in schema and not _json_equal(value, schema["const"]):
            errors.append("%s: expected const %r" % (path, schema["const"]))
        if "enum" in schema:
            choices = schema["enum"]
            if not any(_json_equal(value, choice) for choice in choices):
                errors.append("%s: %r is not one of %r" % (path, value, choices))

        if "type" in schema:
            expected = schema["type"]
            names = expected if isinstance(expected, list) else [expected]
            if not any(_is_type(value, name) for name in names):
                errors.append(
                    "%s: expected type %s, got %s"
                    % (path, "/".join(names), _type_name(value))
                )
                # Type mismatch makes most other keyword checks meaningless.
                return

        if "allOf" in schema:
            for idx, sub in enumerate(schema["allOf"]):
                self._validate(value, sub, "%s/allOf[%d]" % (path, idx), errors)
        if "anyOf" in schema:
            branch: List[List[str]] = []
            for sub in schema["anyOf"]:
                local: List[str] = []
                self._validate(value, sub, path, local)
                branch.append(local)
            if all(local for local in branch):
                errors.append("%s: does not match anyOf" % path)
        if "oneOf" in schema:
            matches = 0
            branch_errors: List[List[str]] = []
            for sub in schema["oneOf"]:
                local: List[str] = []
                self._validate(value, sub, path, local)
                branch_errors.append(local)
                if not local:
                    matches += 1
            if matches != 1:
                errors.append(
                    "%s: expected exactly one oneOf match, got %d (%s)"
                    % (path, matches, "; ".join(
                        e[0] for e in branch_errors if e) or "no detail")
                )
        if "not" in schema:
            local = []
            self._validate(value, schema["not"], path, local)
            if not local:
                errors.append("%s: matches forbidden 'not' schema" % path)

        if isinstance(value, str):
            if "minLength" in schema and len(value) < schema["minLength"]:
                errors.append(
                    "%s: string shorter than minLength %d" % (path, schema["minLength"])
                )
            if "pattern" in schema and not re.search(schema["pattern"], value):
                errors.append("%s: string does not match pattern %r"
                              % (path, schema["pattern"]))

        if isinstance(value, (int, float)) and not isinstance(value, bool):
            if "minimum" in schema and value < schema["minimum"]:
                errors.append("%s: value %r below minimum %r"
                              % (path, value, schema["minimum"]))
            if "maximum" in schema and value > schema["maximum"]:
                errors.append("%s: value %r above maximum %r"
                              % (path, value, schema["maximum"]))

        if isinstance(value, list):
            if "minItems" in schema and len(value) < schema["minItems"]:
                errors.append("%s: fewer than minItems %d" % (path, schema["minItems"]))
            if "maxItems" in schema and len(value) > schema["maxItems"]:
                errors.append("%s: more than maxItems %d" % (path, schema["maxItems"]))
            if schema.get("uniqueItems") is True:
                seen: List[Any] = []
                for item in value:
                    if any(_json_equal(item, prior) for prior in seen):
                        errors.append("%s: array items are not unique" % path)
                        break
                    seen.append(item)
            item_schema = schema.get("items")
            if isinstance(item_schema, dict):
                for idx, item in enumerate(value):
                    self._validate(item, item_schema, "%s[%d]" % (path, idx), errors)

        if isinstance(value, dict):
            required = schema.get("required", [])
            for key in required:
                if key not in value:
                    errors.append("%s: missing required property %r" % (path, key))
            props = schema.get("properties", {})
            for key, sub in props.items():
                if key in value:
                    self._validate(value[key], sub, "%s.%s" % (path, key), errors)
            if "propertyNames" in schema:
                for key in value:
                    local: List[str] = []
                    self._validate(key, schema["propertyNames"],
                                   "%s.<key %r>" % (path, key), local)
                    errors.extend(local)
            additional = schema.get("additionalProperties", True)
            for key, child in value.items():
                if key in props:
                    continue
                if additional is False:
                    errors.append("%s: unexpected property %r" % (path, key))
                elif isinstance(additional, dict):
                    self._validate(child, additional, "%s.%s" % (path, key), errors)
