import PropTypes from 'prop-types'

function Conversation({ c, i, goToConversation }) {
  return (
    // eslint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- edge's click-only target, kept as edge's
    <div className="list-row list-row-owned" onClick={goToConversation} key={i}>
      <span className="list-title-cell">
        <span className="list-title">{c.topic}</span>
        {c.description && <span className="list-description"> {c.description}</span>}
        {c.parent_url && (
          <span className="list-embed" data-testid="embed-page">
            {' '}
            {`Embedded on ${c.parent_url}`}
          </span>
        )}
      </span>
      <span className="list-people"> {c.participant_count} participants</span>
    </div>
  )
}

Conversation.propTypes = {
  c: PropTypes.shape({
    topic: PropTypes.string,
    description: PropTypes.string,
    parent_url: PropTypes.string,
    participant_count: PropTypes.number
  }),
  i: PropTypes.number.isRequired,
  goToConversation: PropTypes.func.isRequired
}

export default Conversation
