# Temporal worker example

Install the SDK with the Temporal adapter:

```sh
uv add 'cfbrouter[temporal]'
```

`worker.py` shows the application-owned boundaries: `ApplicationStorage` loads an
immutable `Job` by reference and saves a `Result` idempotently outside Temporal. Put
the cfbrouter URL and token in `CFBROUTER_URL` and `CFBROUTER_API_KEY`; configure
`TEMPORAL_ADDRESS`, `TEMPORAL_NAMESPACE`, `TEMPORAL_TASK_QUEUE`, and
`CFBROUTER_APPLICATION_ID` for the worker.

The parent workflow input contains only IDs, a deadline, and an external `envelope_ref`.
It starts the child with `workflow_id_for(app_id, request_id)`. The Activity loads the
stored job, submits it using the same ID and exact serialized bytes on transient retry,
and the inbox subscriber signals the child before acknowledging the delivery. When the
job is terminal, the Activity saves its result through `save_result_once`; only the ID
and terminal status are returned into Temporal history.

Configure the application's `temporal` inbox and grant the worker `jobs:submit`,
`jobs:read`, `jobs:cancel`, `inbox:receive`, and `inbox:ack`. The storage implementation
must make `save_result_once` idempotent by request ID. Keep prompts, model output,
embeddings, credentials, and full error details out of Workflow inputs and return values.
