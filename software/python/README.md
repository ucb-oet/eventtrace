<!-- The Python producer's package page: what it records, how to install it, and where its API is documented. -->

# EventTrace Python producer

Record events from Python models in EventTrace's trace format and JSON
manifest. Models supply their own global cycles and object IDs. The writer holds
only the chunk being built and the cycles the model has not advanced past, and
has no runtime dependencies.

Requires Python 3.11 or newer. Install a release from git, by its tag:

```sh
python3 -m pip install \
  "eventtrace @ git+https://github.com/ucb-oet/eventtrace@python/v1.0.0#subdirectory=software/python"
```

The package does not require Chipyard, Chisel, or the Rust reader. Declare event
schemas on model classes with `@object_type` and `@event`, then bind model objects
to a `Writer`. Event method bodies are declarations replaced by recorders, so
they must not contain simulation behavior. Calls such as `instruction.fetch(cycle)`
record the model's supplied time and identity. A `.gz` output suffix enables gzip.

See [Recording from Python](https://github.com/ucb-oet/eventtrace/blob/main/docs/software/python.md)
and [trace format](https://github.com/ucb-oet/eventtrace/blob/main/docs/formats.md)
for the declaration API, lifecycle rules, and manifest contract.

The separately built EventTrace reader converts recordings to Perfetto and
waterfall views. The producer and reader live in the same repository so their format
compatibility can be tested together.
