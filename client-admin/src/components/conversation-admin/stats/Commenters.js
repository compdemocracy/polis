// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import PropTypes from 'prop-types'
import MonitorChart from './MonitorChart'

const Commenters = ({ size, height, firstCommentTimes }) => {
  if (firstCommentTimes.length <= 1) return null /* handle seed commenter */
  return (
    <MonitorChart
      people="Commenters"
      event="comment"
      times={firstCommentTimes}
      size={size}
      height={height}
    />
  )
}

Commenters.propTypes = {
  size: PropTypes.number.isRequired,
  height: PropTypes.number,
  firstCommentTimes: PropTypes.array.isRequired
}

export default Commenters
