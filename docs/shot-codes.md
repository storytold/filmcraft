# Shot-code schemes and numbering

The engine commands shotCodes.encodeScheme and shotCodes.decodeScheme exchange
a portable JSON scheme. Save the encoded JSON to a shared settings file and
read it back through an authorized file tool or editor. For example:

```json
{"project":"SHOW","episode":"E01","middle":{"source":"typed","value":"A"},"padding":4,"step":10,"perScene":true}
```

The middle source can be none, typed, previous, or clipName. For previous,
supply the preceding resolved middle component in cut order. For clipName,
supply literal prefix and suffix to strip from the clip name. Components
contain ASCII letters, digits or underscores. Per-scene schemes require a scene
component. The namespace joins components with hyphens before the padded number.

shotCodes.allocate accepts the scheme, scene, previous and clipName as applicable,
a count, all existing codes in used, and optional left and right committed
neighbours. Supply these in cut order by requesting a batch for each gap.
Between neighbours, free numbers are distributed evenly. At an end, the step
controls spacing. Existing codes are never changed. Duplicate existing codes,
invalid components and exhausted gaps return an error for the caller to resolve.
Persist the returned codes with the editorial records before requesting another
allocation. This command does not create markers or burn-ins.

The used inventory must contain at most 100,000 codes and 16 MiB of decoded
UTF-8 string data. Supply the complete inventory on each request.
Never truncate or partition it to bypass the limits, since that can hide
collisions. An oversized inventory is rejected.
