"""Stdlib-only JSON Schema subset validator for Phase 2 parity schemas.

Supports the keywords used by phase2/schemas/*.json:
  type, properties, required, additionalProperties, items, const, enum,
  pattern, minLength, minItems, minimum, oneOf, $ref (local JSON pointers),
  and the annotation keywords ($schema, $id, title, description, default).
No third-party dependencies; works on Python 3.9+.
"""

from __future__ import annotations

import json
import re
from typing import Any, Iterable, List, Optional


class SchemaError(Exception):
    pass


def _json_type(value: Any) -> str:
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


def _type_matches(value: Any, expected: str) -> bool:
    actual = _json_type(value)
    if expected == "number":
        return actual in ("integer", "number")
    if expected == "integer":
        return actual == "integer"
    return actual == expected


def _json_equal(a: Any, b: Any) -> bool:
    """Type-aware JSON equality (bool is not int)."""
    ta, tb = _json_type(a), _json_type(b)
    if ta != tb:
        if {ta, tb} <= {"integer", "number"}:
            return a == b
        return False
    if isinstance(a, list):
        return len(a) == len(b) and all(_json_equal(x, y) for x, y in zip(a, b))
    if isinstance(a, dict):
        if set(a.keys()) != set(b.keys()):
            return False
        return all(_json_equal(a[k], b[k]) for k in a)
    return a == b


def _resolve_ref(ref: str, root: dict) -> dict:
    if not ref.startswith("#"):
        raise SchemaError(f"unsupported non-local $ref: {ref}")
    node: Any = root
    path = ref[1:]
    if path in ("", "/"):
        return node
    for raw_part in path.lstrip("/").split("/"):
        part = raw_part.replace("~1", "/").replace("~0", "~")
        if not isinstance(node, dict) or part not in node:
            raise SchemaError(f"unresolvable $ref: {ref}")
        node = node[part]
    if not isinstance(node, dict):
        raise SchemaError(f"$ref does not point to a schema object: {ref}")
    return node


def _iter_errors(
    instance: Any,
    schema: Any,
    root: dict,
    path: str,
    *,
    depth: int = 0,
) -> Iterable[str]:
    if depth > 200:
        yield f"{path}: schema recursion too deep"
        return
    if schema is True or schema == {} or schema is None:
        return
    if schema is False:
        yield f"{path}: schema is false"
        return
    if not isinstance(schema, dict):
        yield f"{path}: invalid schema node {schema!r}"
        return

    if "$ref" in schema:
        target = _resolve_ref(schema["$ref"], root)
        yield from _iter_errors(instance, target, root, path, depth=depth + 1)
        return

    if "type" in schema:
        expected = schema["type"]
        types = expected if isinstance(expected, list) else [expected]
        if not any(_type_matches(instance, t) for t in types):
            yield (
                f"{path}: expected type {expected!r}, got {_json_type(instance)!r}"
            )
            return

    if "const" in schema:
        if not _json_equal(instance, schema["const"]):
            yield f"{path}: expected const {schema['const']!r}, got {instance!r}"

    if "enum" in schema:
        if not any(_json_equal(instance, option) for option in schema["enum"]):
            yield f"{path}: value {instance!r} not in enum {schema['enum']!r}"

    if isinstance(instance, str):
        if "minLength" in schema and len(instance) < schema["minLength"]:
            yield (
                f"{path}: string shorter than minLength "
                f"{schema['minLength']} (got {len(instance)})"
            )
        if "pattern" in schema:
            if re.search(schema["pattern"], instance) is None:
                yield (
                    f"{path}: string {instance!r} does not match pattern "
                    f"{schema['pattern']!r}"
                )

    if isinstance(instance, (int, float)) and not isinstance(instance, bool):
        if "minimum" in schema and instance < schema["minimum"]:
            yield (
                f"{path}: number {instance!r} is less than minimum "
                f"{schema['minimum']!r}"
            )

    if isinstance(instance, list):
        if "minItems" in schema and len(instance) < schema["minItems"]:
            yield (
                f"{path}: array has {len(instance)} items, fewer than "
                f"minItems {schema['minItems']}"
            )
        if "items" in schema:
            item_schema = schema["items"]
            if isinstance(item_schema, dict):
                for idx, item in enumerate(instance):
                    yield from _iter_errors(
                        item, item_schema, root, f"{path}[{idx}]", depth=depth + 1
                    )

    if isinstance(instance, dict):
        props = schema.get("properties", {})
        for req in schema.get("required", []):
            if req not in instance:
                yield f"{path}: missing required property {req!r}"
        for key, value in instance.items():
            if key in props:
                yield from _iter_errors(
                    value, props[key], root, f"{path}.{key}", depth=depth + 1
                )
            else:
                addl = schema.get("additionalProperties", True)
                if addl is False:
                    yield f"{path}: additional property {key!r} is not allowed"
                elif isinstance(addl, dict):
                    yield from _iter_errors(
                        value, addl, root, f"{path}.{key}", depth=depth + 1
                    )

    if "oneOf" in schema:
        matches = 0
        first_errors: List[str] = []
        for idx, sub in enumerate(schema["oneOf"]):
            sub_errors = list(
                _iter_errors(instance, sub, root, path, depth=depth + 1)
            )
            if not sub_errors:
                matches += 1
            elif idx == 0:
                first_errors = sub_errors
            if matches > 1:
                break
        if matches != 1:
            detail = ""
            if matches == 0 and first_errors:
                detail = f" (first branch: {first_errors[0]})"
            yield (
                f"{path}: oneOf expected exactly 1 matching schema, "
                f"got {matches}{detail}"
            )


def validate(instance: Any, schema: dict) -> List[str]:
    return list(_iter_errors(instance, schema, schema, "$"))


def validate_file(instance: Any, schema_path: str) -> List[str]:
    with open(schema_path, "r", encoding="utf-8") as fh:
        schema = json.load(fh)
    return validate(instance, schema)
