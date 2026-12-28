# Audit report for {{ v.start_url }}

Overall score: **{{ v.score }}/100** ({{ v.band_label }}). {{ v.pages_count }} {% if v.pages_count == 1 %}page{% else %}pages{% endif %} audited on {{ v.generated_at }} in {{ v.duration }}.
{%- if v.final_url != v.start_url %}

The start URL redirected to {{ v.final_url }}.
{%- endif %}

{%- if let Some(c) = v.changes %}

## Changes since {{ c.baseline }}

Score change: **{{ c.score_change }}**. {{ c.fixed.len() }} fixed, {{ c.new_failures.len() }} new {% if c.new_failures.len() == 1 %}issue{% else %}issues{% endif %}, {{ c.pages_added }} pages added, {{ c.pages_removed }} removed.{% if c.not_compared > 0 %} {{ c.not_compared }} {% if c.not_compared == 1 %}issue{% else %}issues{% endif %} not compared: {% if c.not_compared == 1 %}its check{% else %}their checks{% endif %} ran in only one of the two runs (for example one run with `--browser` and one without), and the score change includes that.{% endif %}
{% if !c.categories.is_empty() %}
| Category | Before | After | Change |
| --- | --- | --- | --- |
{%- for (name, before, after, change) in c.categories %}
| {{ name }} | {{ before }} | {{ after }} | {{ change }} |
{%- endfor %}
{% endif -%}
{% if !c.fixed.is_empty() %}
**Fixed**

| Rule | Page | Was |
| --- | --- | --- |
{%- for (rule, url, message) in c.fixed %}
| {{ rule }} | {{ url }} | {{ message }} |
{%- endfor %}
{% endif -%}
{% if !c.new_failures.is_empty() %}
**New issues**

| Rule | Page | Message |
| --- | --- | --- |
{%- for (rule, url, message) in c.new_failures %}
| {{ rule }} | {{ url }} | {{ message }} |
{%- endfor %}
{% endif -%}
{%- endif %}

## Category scores
{% if v.categories.is_empty() %}
No checks ran.
{% else %}
| Category | Score | Fail | Warn | Pass |
| --- | --- | --- | --- | --- |
{%- for c in v.categories %}
| {{ c.name }} | {{ c.score }} | {{ c.fail }} | {{ c.warn }} | {{ c.pass }} |
{%- endfor %}
{% endif %}
{%- if let Some(site) = v.site %}
## Site-wide
{% if site.issues.is_empty() %}
{% if site.passed == 0 %}No site-wide issues.{% else if site.passed == 1 %}The site-wide check passed.{% else %}All {{ site.passed }} site-wide checks passed.{% endif %}
{% else %}
| Status | Rule | Message | Pages |
| --- | --- | --- | --- |
{%- for f in site.issues %}
| {{ f.word }} | {{ f.rule_id }} | {{ f.message }} | {% for u in f.urls %}{{ u }}{% if !loop.last %}<br>{% endif %}{% endfor %} |
{%- endfor %}
{% if site.passed > 0 %}
{{ site.passed }} other site-wide {% if site.passed == 1 %}check{% else %}checks{% endif %} passed.
{% endif -%}
{% endif -%}
{% for g in site.metric_groups %}
{%- if !g.values.is_empty() %}
| Metric | Value | Status | Note |
| --- | --- | --- | --- |
{%- for m in g.values %}
| {{ m.label }} | {{ m.value }} | {% if m.status.is_empty() %}-{% else %}{{ m.status }}{% endif %} | {{ m.note }} |
{%- endfor %}
{% endif -%}
{%- for t in g.tables %}
**{{ t.label }}**{% if !t.caption.is_empty() %} ({{ t.caption }}){% endif %}
{% if t.rows.is_empty() %}
None found.
{% else %}
|{% for c in t.columns %} {{ c }} |{% endfor %}
|{% for c in t.columns %} --- |{% endfor %}
{%- for r in t.rows %}
|{% for cell in r %} {{ cell }} |{% endfor %}
{%- endfor %}
{% endif -%}
{% endfor -%}
{% endfor %}
{% endif %}
## Pages
{% for p in v.pages %}
### {{ p.url }} (score {{ p.score }}/100)
{% if let Some(f) = p.final_url %}
Final URL: {{ f }}
{% endif -%}
{% if let Some(e) = p.error %}
Could not fetch this page: {{ e }}
{% else if p.status >= 400 %}
HTTP status {{ p.status }}.
{% endif -%}
{% for g in p.groups %}
#### {{ g.name }}
{% if g.issues.is_empty() %}
All {{ g.passed }} checks passed.
{% else %}
| Status | Rule | Message | Evidence |
| --- | --- | --- | --- |
{%- for f in g.issues %}
| {{ f.word }} | {{ f.rule_id }} | {{ f.message }} | {% if let Some(e) = f.evidence %}{{ e }}{% endif %} |
{%- endfor %}
{% if g.passed > 0 %}
{{ g.passed }} other {% if g.passed == 1 %}check{% else %}checks{% endif %} passed.
{% endif -%}
{% endif -%}
{% endfor -%}
{% if !p.metric_groups.is_empty() %}
#### Measurements
{% for g in p.metric_groups %}
##### {{ g.name }}
{% if !g.values.is_empty() %}
| Metric | Value | Status | Note |
| --- | --- | --- | --- |
{%- for m in g.values %}
| {{ m.label }} | {{ m.value }} | {% if m.status.is_empty() %}-{% else %}{{ m.status }}{% endif %} | {{ m.note }} |
{%- endfor %}
{% endif -%}
{% for t in g.tables %}
**{{ t.label }}**{% if !t.caption.is_empty() %} ({{ t.caption }}){% endif %}
{% if t.rows.is_empty() %}
None found.
{% else %}
|{% for c in t.columns %} {{ c }} |{% endfor %}
|{% for c in t.columns %} --- |{% endfor %}
{%- for r in t.rows %}
|{% for cell in r %} {{ cell }} |{% endfor %}
{%- endfor %}
{% endif -%}
{% endfor -%}
{% endfor -%}
{% endif -%}
{% endfor -%}
{% if !v.skipped.is_empty() %}
## Skipped rules

| Reason | Rules |
| --- | --- |
{%- for (reason, ids) in v.skipped %}
| {{ reason }} | {{ ids }} |
{%- endfor %}
{% endif -%}
{% if !v.blocked.is_empty() %}
## Blocked by robots.txt

| URL | Rule |
| --- | --- |
{%- for (url, rule) in v.blocked %}
| {{ url }} | {{ rule }} |
{%- endfor %}
{% endif %}
---

sitevet {{ v.version }}, report schema {{ v.schema_version }}.
