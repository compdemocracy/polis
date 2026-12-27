// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import PropTypes from 'prop-types'
import NumberCard from './NumberCard'

const NumberCards = ({ data }) => {
  const averageVotes = (data.voteTimes.length / data.firstVoteTimes.length).toFixed(2)
  return (
    <div className="stats-numbers">
      <NumberCard datum={data.firstVoteTimes.length} subheading="participants voted" icon="users" />
      <NumberCard datum={data.voteTimes.length} subheading="votes cast" icon="tags" />
      <NumberCard
        datum={isNaN(averageVotes) ? 0 : Number(averageVotes)}
        subheading="votes per voter"
      />
      <NumberCard
        datum={data.firstCommentTimes.length}
        subheading="participants who commented"
        icon="users"
      />
      <NumberCard
        datum={data.commentTimes.length}
        subheading="comments submitted"
        icon="comments"
      />
    </div>
  )
}

NumberCards.propTypes = {
  data: PropTypes.shape({
    firstVoteTimes: PropTypes.arrayOf(PropTypes.number),
    firstCommentTimes: PropTypes.arrayOf(PropTypes.number),
    voteTimes: PropTypes.arrayOf(PropTypes.number),
    commentTimes: PropTypes.arrayOf(PropTypes.number)
  })
}

export default NumberCards
