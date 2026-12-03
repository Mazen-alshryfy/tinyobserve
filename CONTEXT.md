# tinyobserve

A low-footprint observability backend that receives logs, metrics and traces from an OpenTelemetry Collector, stores them, and lets people query them. Monitors and alerts exist. Dashboards are defined in the config file or in their own files, and shown on a web page.

## Language

**Signal**:
One of the three kinds of telemetry: logs, metrics or traces.
_Avoid_: data type, telemetry type

**Batch**:
One OTLP export request for one Signal. A Batch is acknowledged only after its data is durably stored. A retried Batch is stored once: rows a day file already committed for it are skipped. Log records, metric points and spans that cannot be stored are set aside and counted in a 200 reply: a metric kind that is not supported, a missing or invalid span ID, or a timestamp older than the Retention of its Signal or more than 1 hour in the future.
_Avoid_: payload, chunk

**Query**:
A structured description of what to read from one Signal: a time range, filters and, for metrics, an aggregation. Monitors and dashboards store Queries as they are.
_Avoid_: search, request, expression

**Retention**:
How long data of one Signal is kept before it is deleted. A global disk cap can delete data sooner, oldest first, whatever its Signal. It never deletes today's data: when only today's data is left above the cap, Batches are refused until space is freed.
_Avoid_: TTL, expiry

**API token**:
A secret from `api.tokens` that grants read access to the query API and to the MCP endpoint at `/mcp`, which accepts it as a Bearer header only.
_Avoid_: read token, password

**Session**:
A browser's signed-in state: an HttpOnly cookie carrying an API token.
_Avoid_: login

### Alerting

**Monitor**:
A Query, a condition and an evaluation interval, defined by a person. A Monitor watches metrics, or logs: a log Monitor counts the matching lines of each Step. One Monitor can produce several Alerts.
_Avoid_: rule, check, alert rule

**Alert**:
The state of one group of a Monitor's Query: `ok`, `firing` or `no_data`. A Monitor without `by` labels has exactly one Alert. A log Monitor never goes to `no_data`, because a count of 0 is data.
_Avoid_: incident, event, alarm

**Notification**:
A message sent through a Connector when an Alert changes state.
_Avoid_: alert (for the message itself), page

**Connector**:
A named destination that Notifications are delivered to, such as one ntfy topic on one server or one webhook URL.
_Avoid_: channel, integration, notifier, sink

### Dashboards

**Dashboard**:
A named, titled, ordered list of Panels with a default time range, defined in the config file or in its own file in the `dashboards` directory, which names it, and reloaded on SIGHUP. It has at most one Variable.
_Avoid_: board, screen, view

**Panel**:
One Query shown with one visualization, set by its `kind`: `timeseries`, `value` or `logs`. `timeseries`, `value` and `logs` are built. A `value` Panel shows one number per Group for the whole time range. A Panel never sends Notifications. Its Query has no Step: the Step follows the time range.
_Avoid_: widget, tile, chart

**Variable**:
A Dashboard-wide filter on one attribute such as `deployment.environment`, with a fixed list of values from the config. The reader picks one from a dropdown and it applies to every Panel's Query. The first value is the default. It is an attribute filter, not a service.
_Avoid_: template variable, parameter

### Metrics

**Self-metric**:
A metric that tinyobserve records about itself, under the service `tinyobserve`. It is written straight to the metrics store and never goes through ingest, so it is never set aside or refused itself.
_Avoid_: internal metric, meta-metric, own telemetry

**Series**:
One metric name together with one exact set of resource and data-point attributes. Every metric point belongs to exactly one Series.
_Avoid_: time series, stream, metric (when the labelled instance is meant)

**Tag**:
A resource attribute or data-point attribute of a Series. Shown together on the Metrics page, marked by kind, since queries filter them differently.

**Point**:
One timestamped value of a Series: a number for Gauges and Sums, a count, sum and bucket counts for Histograms, and a count, sum and (quantile, value) pairs for Summaries.
_Avoid_: sample, datapoint, measurement

**Step**:
The width of the time slices a metric Query returns one value for, counted from the Query's start. A log Monitor counts the lines of one Step.
_Avoid_: interval, resolution, bucket

**Group**:
The Series of a metric Query that share the same values for its `by` labels. The Query returns one value per Step for each Group. A log Monitor groups the matching lines the same way.
_Avoid_: facet, series (for the result)

### Traces

**Trace**:
All Spans sharing one trace ID. A Trace whose Spans start on different UTC days is split across day files.
_Avoid_: transaction, request

**Span**:
One timed operation of a Trace, with its attributes, events, links and status.
_Avoid_: segment

**Root**:
The Span of a Trace without a parent. A Trace whose older day file was deleted can have none, and is then reported incomplete.
_Avoid_: entry span, top span
