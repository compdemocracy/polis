import PropTypes from 'prop-types'

const Pagination = ({ pagination, onPageChange, loading = false }) => {
  if (
    !pagination ||
    pagination.total === 0 ||
    (pagination.offset === 0 && pagination.total <= pagination.limit)
  ) {
    return null
  }

  const { limit, offset, total, hasMore } = pagination
  const currentPage = Math.floor(offset / limit) + 1
  const totalPages = Math.ceil(total / limit)

  const handlePrevious = () => {
    if (offset > 0) {
      const newOffset = Math.max(0, offset - limit)
      onPageChange(newOffset, limit)
    }
  }

  const handleNext = () => {
    if (hasMore) {
      const newOffset = offset + limit
      onPageChange(newOffset, limit)
    }
  }

  const handleFirst = () => {
    if (offset > 0) {
      onPageChange(0, limit)
    }
  }

  const handleLast = () => {
    if (hasMore) {
      const lastOffset = Math.floor((total - 1) / limit) * limit
      onPageChange(lastOffset, limit)
    }
  }

  const startItem = offset + 1
  const endItem = Math.min(offset + limit, total)

  return (
    <nav className="codes-pagination" aria-label="Pagination">
      <p>
        {offset >= total
          ? `${total} items on earlier pages`
          : `Showing ${startItem}-${endItem} of ${total} items`}
      </p>

      <div className="codes-pagination-controls">
        <button
          type="button"
          className="admin-button"
          onClick={handleFirst}
          disabled={offset === 0 || loading}>
          First
        </button>

        <button
          type="button"
          className="admin-button"
          onClick={handlePrevious}
          disabled={offset === 0 || loading}>
          Previous
        </button>

        {offset < total && (
          <span className="codes-pagination-page">
            Page {currentPage} of {totalPages}
          </span>
        )}

        <button
          type="button"
          className="admin-button"
          onClick={handleNext}
          disabled={!hasMore || loading}>
          Next
        </button>

        <button
          type="button"
          className="admin-button"
          onClick={handleLast}
          disabled={!hasMore || loading}>
          Last
        </button>
      </div>
    </nav>
  )
}

Pagination.propTypes = {
  pagination: PropTypes.shape({
    limit: PropTypes.number.isRequired,
    offset: PropTypes.number.isRequired,
    total: PropTypes.number.isRequired,
    hasMore: PropTypes.bool.isRequired
  }),
  onPageChange: PropTypes.func.isRequired,
  loading: PropTypes.bool,
  pageSize: PropTypes.number
}

export default Pagination
