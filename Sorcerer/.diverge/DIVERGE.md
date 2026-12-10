---
{
  "type": "tool",
  "name": "sorcerer",
  "description": "A tool an agent runs Python with, to use its other tools from a program. For now it installs the packages a program imports.",
  "schema": {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "title": "Arguments",
    "description": "The arguments a tool of this image is made with: none.",
    "type": "object",
    "additionalProperties": false
  },
  "memory": 268435456,
  "disk": 1073741824,
  "mode": "lazy",
  "scope": "instance"
}
---
# Sorcerer

The tool an agent runs Python with. Source:
[github.com/divergenetwork/Sorcerer](https://github.com/divergenetwork/Sorcerer).

## Arguments

```json
{}
```

It takes none, and no credential.
