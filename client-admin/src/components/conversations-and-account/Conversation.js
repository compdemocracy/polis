import PropTypes from 'prop-types'

// Timestamps can arrive as milliseconds, as a string of milliseconds or as a date string.
export const toDate = (value) => {
  if (value === null || value === undefined || value === '') return null
  const date = new Date(/^\d+$/.test(value) ? Number(value) : value)
  return Number.isNaN(date.getTime()) ? null : date
}

// Wide tables show the number under its column heading. Stacked rows show the whole phrase,
// which is also what assistive technology reads at every width.
export const ListCount = ({ value, singular, plural }) => {
  const known = value !== null && value !== undefined
  const number = known ? Number(value).toLocaleString('en-US') : '—'
  const phrase = known
    ? `${number} ${Number(value) === 1 ? singular : plural}`
    : `${plural} not available`
  return (
    <>
      <span className="list-number" aria-hidden="true">
        {number}
      </span>
      <span className="list-phrase">{phrase}</span>
    </>
  )
}

ListCount.propTypes = {
  value: PropTypes.oneOfType([PropTypes.number, PropTypes.string]),
  singular: PropTypes.string.isRequired,
  plural: PropTypes.string.isRequired
}

export const ListDate = ({ label, value }) => {
  const date = toDate(value)
  return (
    <>
      <span className="list-label">{label} </span>
      {date ? (
        <time dateTime={date.toISOString()}>
          {date.toLocaleDateString('en-GB', { year: 'numeric', month: 'short', day: 'numeric' })}
        </time>
      ) : (
        '—'
      )}
    </>
  )
}

ListDate.propTypes = {
  label: PropTypes.string.isRequired,
  value: PropTypes.oneOfType([PropTypes.number, PropTypes.string])
}

export const ListStatus = ({ active, activeLabel, inactiveLabel }) => {
  if (active === null || active === undefined) return '—'
  return (
    <span className={active ? 'list-state-mark list-state-on' : 'list-state-mark'}>
      {active ? activeLabel : inactiveLabel}
    </span>
  )
}

ListStatus.propTypes = {
  active: PropTypes.bool,
  activeLabel: PropTypes.string.isRequired,
  inactiveLabel: PropTypes.string.isRequired
}

export const ListTitle = ({ topic, href, onOpen, children }) => {
  const handleClick = (event) => {
    // Leave modified clicks to the browser, so the link can open in a new tab or window.
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    onOpen()
  }

  // The link is the control. Its clicks bubble to the wrapper, which also makes the text below
  // the title clickable.
  return (
    <div className="list-title-cell" role="presentation" onClick={handleClick}>
      <a className="list-title" href={href}>
        <bdi>{topic || 'Untitled conversation'}</bdi>
      </a>
      {children}
    </div>
  )
}

ListTitle.propTypes = {
  topic: PropTypes.string,
  href: PropTypes.string,
  onOpen: PropTypes.func.isRequired,
  children: PropTypes.node
}

function Conversation({
  c,
  href,
  goToConversation,
  showComments = false,
  showDescription = false
}) {
  return (
    <tr>
      <th scope="row">
        <ListTitle topic={c.topic} href={href} onOpen={goToConversation}>
          {showDescription && c.description ? (
            <p className="list-description" dir="auto">
              {c.description}
            </p>
          ) : null}
          {c.parent_url ? (
            <p className="list-embed" data-testid="embed-page">
              {`Embedded on ${c.parent_url}`}
            </p>
          ) : null}
        </ListTitle>
      </th>
      <td className="list-people">
        <ListCount value={c.participant_count} singular="participant" plural="participants" />
      </td>
      {showComments ? (
        <td className="list-comments">
          <ListCount value={c.comment_count} singular="comment" plural="comments" />
        </td>
      ) : null}
      <td className="list-status">
        <ListStatus active={c.is_active} activeLabel="Open" inactiveLabel="Closed" />
      </td>
      <td className="list-date">
        <ListDate label="Created" value={c.created} />
      </td>
    </tr>
  )
}

Conversation.propTypes = {
  c: PropTypes.shape({
    topic: PropTypes.string,
    description: PropTypes.string,
    parent_url: PropTypes.string,
    participant_count: PropTypes.number,
    comment_count: PropTypes.number,
    is_active: PropTypes.bool,
    created: PropTypes.oneOfType([PropTypes.number, PropTypes.string])
  }).isRequired,
  href: PropTypes.string,
  goToConversation: PropTypes.func.isRequired,
  showDescription: PropTypes.bool,
  showComments: PropTypes.bool
}

export default Conversation
