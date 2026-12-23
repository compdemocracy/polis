// The topic report page, /report_polis2_beta/<report id> and the addresses under
// it, and /collective_statements_polis2_beta/<report id>, in a real browser with
// every non-local host blocked. The topic report route is answered with the report document's own fixtures, written by its
// contract (queue-rs/polis-contracts/tests/fixtures/topic-report): a made-up
// conversation with three groups and every kind of text, and a public one
// (biodiversity) with numbers only. Without that answer the route is switched
// off in this stack, and the page says so quietly.

const FIXTURES = '../queue-rs/polis-contracts/tests/fixtures/topic-report'
const ROUTE = '**/api/v3/delphi/topicReport*'
const REPORT_ID = 'r2topicreportfixture'
const PAGE = `/report_polis2_beta/${REPORT_ID}`
// Every collective statement of the report, as cards (the page's own address in the client; nginx routes it to the same page).
const STATEMENTS = `/collective_statements_polis2_beta/${REPORT_ID}`

const LOCAL_HOST = String.raw`(?:localhost|127\.0\.0\.1|\[::1\])(?::\d+)?`
const NON_LOCAL_URL = new RegExp(String.raw`^(?!https?://${LOCAL_HOST}/)[a-z][a-z0-9+.-]*://`, 'i')
// Closing beacons of pages that specs before this one loaded (see topic-map-page.cy.js).
const OTHER_PAGES_BEACON = 'https://queue.simpleanalyticscdn.com/append'

describe('Topic report page', () => {
  let blocked
  let asked
  let reported
  let mapAsked

  beforeEach(() => {
    blocked = []
    asked = []
    reported = []
    mapAsked = []
    cy.intercept({ url: NON_LOCAL_URL }, (req) => {
      blocked.push(req.url)
      req.destroy()
    })
    cy.intercept('POST', '**/api/v3/clientErrors*', (req) => {
      reported.push(req.body)
      req.reply({ statusCode: 204, body: '' })
    })
  })

  function answerWith(response) {
    cy.intercept('GET', ROUTE, (req) => {
      asked.push({ url: req.url, authorization: req.headers.authorization })
      req.reply(response)
    })
  }
  const withFixture = (name) => cy.readFile(`${FIXTURES}/${name}.json`).then((doc) => answerWith({ statusCode: 200, body: doc }))

  function expectQuiet() {
    cy.wait(500) // a late request or a reported error
    cy.then(() => {
      expect(blocked.filter((url) => url !== OTHER_PAGES_BEACON), 'requests to other hosts').to.deep.equal([])
      expect(reported, 'errors the page reported').to.deep.equal([])
      expect(asked, 'the report, asked for once').to.have.length(1)
      const url = new URL(asked[0].url)
      expect(url.pathname).to.equal('/api/v3/delphi/topicReport')
      expect([...url.searchParams.entries()]).to.deep.equal([['report_id', REPORT_ID]])
      expect(asked[0].authorization, 'no credential').to.equal(undefined)
    })
    cy.window().should((win) => {
      expect(win.document.documentElement.scrollWidth, 'nothing wider than the window').to.be.at.most(win.innerWidth)
    })
  }
  const drawn = () => cy.get('#report[data-state="report"]', { timeout: 20000 })
  // The same report with n topics: its own in order, then again, each copy under
  // an id of its own and inside the copy of its own parent.
  function repeated(doc, n) {
    const len = doc.topics.length
    const idIn = (id, round) => (round ? `${id.split('_')[0]}_${1000 * round + Number(id.split('_')[1])}` : id)
    const topics = Array.from({ length: n }, (_, i) => {
      const round = Math.floor(i / len)
      const t = JSON.parse(JSON.stringify(doc.topics[i % len]))
      t.id = idIn(t.id, round)
      if (t.inside) t.inside = idIn(t.inside, round)
      return t
    })
    return { ...doc, topics }
  }

  it('shows the contents, how the groups differ and every topic open, each statement inside its topic; a sentence opens its comment, a topic closes and opens', () => {
    withFixture('three-groups.report')
    // The topic map is not asked for: there is no small map beside a narrative report.
    cy.intercept('GET', '**/api/v3/delphi/topicMap*', (req) => {
      mapAsked.push(new URL(req.url).search)
      req.reply({ statusCode: 404, body: '' })
    })
    cy.visit(PAGE)
    drawn()
    cy.get('body').should('have.css', 'background-color', 'rgb(255, 255, 255)')
    // A bold table of contents first, then how the groups differ; what sets the groups apart and how to read it are gone.
    // Under the header only the line on how fresh the numbers are, then the contents.
    cy.get('header.top + p.freshness + #contents').should('exist')
    cy.get('#contents > ol > li > a').first().should('have.text', 'Overview')
    // The heading says how many groups there are, spelled, and so does its contents entry.
    // Then how it was generated, how the groups differed, every topic, and what remains.
    cy.get('#contents > ol > li > a').then((a) => expect([...a].map((x) => x.textContent.replace(/\s+\d+$/, ''))).to.deep.equal(['Overview', 'How was this generated?', 'How the three groups differed', 'Every topic', 'Narrative reports', 'Collective statements']))
    cy.get('#contents > ol > li > a').eq(2).should('have.text', 'How the three groups differed')
    cy.get('main h2').first().should('have.text', 'How the three groups differ')
    cy.get('#apart, #contents a[href="#apart"]').should('not.exist')
    cy.get('main').should('not.contain.text', 'sets the groups apart')
    cy.get('#read, #contents a[href="#read"], .ev.is-open').should('not.exist')
    cy.get('main').should('not.contain.text', 'How to read it').and('not.contain.text', 'People were put into groups')
    // A small report lists its topics by name under the contents' entries.
    cy.get('#contents > ol > li').contains('a', 'Every topic').parent().find('.sub a').should('have.length', 4)
    cy.get('#contents .toc-more').should('not.exist')
    cy.get('#groups').should('not.exist')
    cy.contains('#contents a', 'How the three groups differed').click()
    cy.location('hash').should('equal', '#differ')
    cy.get('.pbar').should('not.be.visible')
    cy.get('#differ .intro').should('not.exist')
    cy.get('#differ .gc').should('have.length', 3)
    // The key at the start: one comment's mini graphic, each group's letter joined to its row; each card's name marks its own row.
    cy.get('#differ > h2 + figure.key1 .call svg.callout text').should('have.length', 3).then((t) => expect([...t].map((x) => x.textContent)).to.deep.equal(['A', 'B', 'C']))
    cy.get('#differ figure.key1 svg.callout svg.mg-rows').should('have.length', 1)
    // No caption under the key, and no line under the heading of the comments most representative of the groups.
    cy.get('#differ figure.key1 figcaption, #differ p.sub').should('not.exist')
    // Every barbell line is the same bold black line.
    cy.get('#differ .lane .ln').each((ln) => expect(ln.css('height')).to.equal('5px'))
    // How was this generated? in the contents opens in a new tab, with a drawn arrow out.
    cy.get('#contents').contains('a', 'How was this generated?').should('have.attr', 'target', '_blank').find('svg.out').should('have.length', 1)
    cy.get('#differ .gc h3 .own-at svg.own-mark').should('have.length', 3)
    cy.get('#differ .gc').each((card, i) => cy.wrap(card).find('h3 .own-mark rect').eq(i).should('have.class', 'own'))
    // No part of statements on the report: each is inside its topic, and the contents' entry goes to the first of them.
    cy.get('#statements, #reject, .unit').should('not.exist')
    cy.get('#contents').contains('a', 'Collective statements').should('have.attr', 'href', '#t-1_1')
    cy.get('.trs .sr').should('have.length', 4)
    // At first the topic with a collective statement stands first, and no order is pressed.
    cy.get('.trs .sr').first().should('have.id', 't-1_1')
    cy.get('[data-sort][aria-pressed="true"]').should('not.exist')
    cy.get('[data-scatter] circle').should('have.length', 4)

    cy.get('#t-1_1 .statement .ev-b').first().click()
    cy.get('#t-1_1 .statement .ev').should('have.length', 1).and('contain.text', 'We need to test the water every week.').and('contain.text', 'enough consensus to include: all groups agree').and('not.contain.text', 'comment ')
    cy.get('body').type('{esc}')
    cy.get('.ev[data-open]').should('not.exist')
    // A comment opened from a sentence in a group card has its text and votes, and no status line.
    cy.get('#differ .gc .ev-b').first().click()
    cy.get('#differ .gc .ev[data-open]').should('have.length', 1).find('.ev-t').should('have.length', 1)
    cy.get('#differ .gc .ev[data-open] .bars').should('have.length', 1)
    cy.get('#differ .gc .ev[data-open] .km-t').should('not.exist')
    cy.get('#differ .gc .ev[data-open]').should('not.contain.text', 'consensus to include').and('not.contain.text', 'comment ')
    cy.get('body').type('{esc}')
    cy.get('.ev[data-open]').should('not.exist')
    // A row of the comments most representative of the groups opens to its bars, in place of its mini graphic, and closes back to it.
    cy.get('#differ .lr .lb').first().click()
    cy.get('#differ .lr .ev').should('not.exist')
    cy.get('#differ .lr .pic .bars').should('have.length', 1).find('.fan').should('have.length', 4)
    cy.get('#differ .lr .pic .bars').should('not.contain.text', 'consensus to include').and('not.contain.text', 'important to').and('not.contain.text', 'comment ')
    cy.get('#differ .lr').first().find('.pic svg.mg').should('not.exist')
    cy.get('body').type('{esc}')
    cy.get('#differ .lr .pic .bars').should('not.exist')
    cy.get('#differ .lr').first().find('.pic svg.mg').should('have.length', 1)
    cy.get('#differ .lr .lb').first().click()
    cy.get('#differ .lr .lb').first().click()
    cy.get('#differ .lr .pic .bars').should('not.exist')
    // The group voting mini graphic chooser stands right after how the groups differ, and still redraws every mini graphic.
    cy.get('header.top [data-drawing]').should('not.exist')
    cy.get('#differ + .mgc [data-drawing]').should('have.length', 3)
    cy.get('#differ + .mgc [data-drawing="pile"]').click()
    cy.get('#differ .lr .pic svg.mg-pile').should('have.length.greaterThan', 0)
    cy.get('#differ .lr .pic svg.mg-rows').should('not.exist')
    // The key follows the drawing chosen; with Pile a card's name has no row to mark.
    cy.get('#differ figure.key1 svg.callout svg.mg-pile').should('have.length', 1)
    cy.get('#differ .gc h3 .own-at svg').should('not.exist')
    // The votes legend under the group cards and the statements draws its marks in the drawing chosen.
    cy.get('ul.lg.vt [data-vote]').should('have.length.greaterThan', 1).each((m) => expect(m.find('svg.mg-pile')).to.have.length(1))
    cy.get('#differ + .mgc [data-drawing="lanes"]').click()
    cy.get('#differ figure.key1 svg.callout svg.mg-lanes').should('have.length', 1)
    cy.get('ul.lg.vt [data-vote]').each((m) => expect(m.find('svg.mg-lanes')).to.have.length(1))
    cy.get('ul.lg.vt').first().should('contain.text', '% agree').and('contain.text', '% disagree')
    cy.get('#differ .gc h3 .own-at svg.own-mark').should('have.length', 3)
    cy.get('#differ + .mgc [data-drawing="rows"]').click()
    cy.get('#differ figure.key1 svg.callout svg.mg-rows').should('have.length', 1)
    cy.get('ul.lg.vt i.sw.a[data-vote="a"]').should('have.length.greaterThan', 0)
    cy.get('ul.lg.vt [data-vote] svg').should('not.exist')
    // Each topic row has the topic's chart in small: its dots, and nothing to click on them.
    cy.get('#t-1_1 .sr-h .swarm.mini svg circle.pt2').should('have.length', 5)
    cy.get('.sr-h .swarm.mini [data-dot]').should('not.exist')
    // Every topic's has the full height of its row, few comments or many, and no line along its bottom.
    cy.get('.sr-h .swarm.mini svg').should('have.length', 4).each((svg) => expect(svg).to.have.attr('height', '63'))
    cy.get('.sr-h .swarm.mini svg .ax').should('not.exist')
    // Beside a topic's row, not part of its button, a solid button for each text it can have generated, with the tokens it would read and write.
    cy.get('#t-0_1 > .c-l > .gen').then((b) => expect([...b].map((x) => x.firstChild.textContent)).to.deep.equal(['Generate narrative report', 'Generate collective statement']))
    cy.get('#t-0_1 > .c-l > .gen .tk').each((tk) => expect(tk.text()).to.match(/^[0-9,]+ tokens in[0-9,]+ tokens out$/))
    cy.get('#t-0_1 > .c-l > .gen').first().should('have.css', 'background-color', 'rgb(21, 24, 29)').and('have.css', 'color', 'rgb(255, 255, 255)')
    cy.get('.sr-h .gen, .sr-h .c-l').should('not.exist')
    cy.get('#t-0_0 > .c-l > .gen').should('have.length', 1).and('contain.text', 'Generate narrative report')
    cy.get('#t-1_1 > .c-l').should('contain.text', 'Narrative report').and('contain.text', 'Collective statement').find('button').should('not.exist')
    cy.get('.gen').should('have.length', 6)
    // Pressing one does not open or close the topic.
    cy.get('#t-0_1 > .c-l > .gen').first().click()
    cy.get('#t-0_1 .sr-h').should('have.attr', 'aria-expanded', 'true')
    cy.get('#t-0_1 .sr-b').should('be.visible')
    // No number before a topic: its name leads the row, larger, and no line goes around a topic.
    cy.get('.trs .rk').should('not.exist')
    cy.get('#t-1_1 .sr-h > :first-child').should('have.class', 'nm').and('have.css', 'font-size', '22px')
    cy.get('#t-1_1').should('have.css', 'border-top-style', 'none').and('have.css', 'border-left-style', 'none').and('have.css', 'border-right-style', 'none').and('have.css', 'border-bottom-style', 'none')
    // The legend, the importance key with it, stands under the plot, above the orders and the column names.
    // It speaks of the mini charts in a statement card's words: the chart's threshold and ends, and its legend's kinds of dot.
    cy.get('#table > figure.plate.fig.wide + .bar2 > .tl > .lg.ls').should('contain.text', 'inclusion threshold').and('contain.text', '← all groups disagree').and('contain.text', 'all groups agree →').and('contain.text', 'in the collective statement').and('contain.text', 'share of votes that said important').and('not.contain.text', 'Each dot is a comment.')
    cy.get('#table .bar2 .tl + .sorts').should('exist')
    cy.get('#table > .key, #table > .lg').should('not.exist')
    cy.get('#table > .bar2 + .th').should('exist')
    // The plot of the topics stands right under "Topics", before its legend and orders; its key has three circles of different sizes and no words on size or on the dotted lines.
    cy.get('#table > .tt + figure.plate.fig.wide [data-scatter]').should('exist')
    cy.get('#table > .tt > h2').should('have.text', 'Topics')
    // Against it, a button for every narrative report and one for every collective statement, with their totals.
    cy.get('#table > .tt > .gen-all > .gen').then((b) => expect([...b].map((x) => x.firstChild.textContent)).to.deep.equal(['Generate all narrative reports', 'Generate all collective statements']))
    cy.get('#table > figure.wide > figcaption').should('have.text', 'Topics by importance and group-informed consensus')
    cy.get('#table > figure.wide .key svg.pm circle.sz').should('have.length', 3)
    cy.get('#table > figure.wide .key').should('not.contain.text', 'A larger circle').and('not.contain.text', 'dotted lines')

    // Every topic is open from the start, its collective statement before its narrative report; a reader can close one and open it again.
    cy.get('.trs .sr-h[aria-expanded="true"]').should('have.length', 4)
    cy.get('#t-1_1 .sr-b').should('be.visible').and('contain.text', 'Clean, and green')
    cy.get('#t-1_1 .sr-b .in > :first-child').should('have.class', 'statement')
    // A collective statement in a topic is bounded on every side by the heavy rule.
    cy.get('#t-1_1 .statement').should('have.css', 'border-top-width', '3px').and('have.css', 'border-bottom-width', '3px').and('have.css', 'border-left-width', '3px').and('have.css', 'border-right-width', '3px')
    // No small map beside the narrative report, and the topic map is never asked for.
    cy.get('#t-1_1 .prose').should('be.visible')
    cy.get('.loc, [data-places]').should('not.exist')
    cy.get('main').should('not.contain.text', 'placed by their wording')
    cy.then(() => expect(mapAsked).to.deep.equal([]))
    cy.get('#t-1_1 .sr-h').click()
    cy.get('#t-1_1 .sr-b').should('not.be.visible')
    cy.get('#t-1_1 .sr-h').should('have.attr', 'aria-expanded', 'false').click()
    cy.get('#t-1_1 .sr-b').should('be.visible').and('contain.text', 'Clean, and green')
    cy.get('#t-0_1 .sr-b').should('be.visible').and('not.contain.text', 'Narrative report').find('.cr').should('have.length', 3)
    // No comment in a list shows its number.
    cy.get('.cr').should('not.contain.text', 'comment ')

    cy.contains('[data-sort]', 'Most comments').click()
    cy.get('.trs .sr').first().should('have.id', 't-1_1')
    cy.get('[data-order], [data-view]').should('not.exist')
    expectQuiet()
  })

  it('has a page of every collective statement, as cards, linked to the report; an old address of a statement on the report goes to its topic', () => {
    withFixture('three-groups.report')
    cy.visit(STATEMENTS)
    drawn()
    cy.get('h1').should('have.text', 'Collective statements')
    cy.get('.wall .crumb a').should('have.text', 'The report').and('have.attr', 'href', PAGE)
    cy.get('#statements .unit').should('have.length', 1)
    // A statement card has only how it was made under it.
    cy.get('#s-1_1 footer p').should('have.length', 1).find('a.by').should('have.length', 1)
    cy.get('#s-1_1 footer').should('not.contain.text', 'run on').and('not.contain.text', 'people,')
    cy.get('#s-1_1 .ev-b').first().click()
    cy.get('#s-1_1 .ev').should('have.length', 1).and('contain.text', 'We need to test the water every week.').and('contain.text', 'enough consensus to include: all groups agree').and('not.contain.text', 'comment ')
    cy.get('body').type('{esc}')
    cy.get('.ev[data-open]').should('not.exist')
    // Under the statement, its line, chart and legend are closed at first; one control opens them.
    cy.get('#s-1_1 .from > details.fold').should('not.have.attr', 'open')
    // Cypress counts what is inside a closed details element as visible: the closed one is only as tall as its control.
    cy.get('#s-1_1 .from > details.fold').should(([d]) => expect(d.getBoundingClientRect().height).to.be.closeTo(d.querySelector('summary').getBoundingClientRect().height, 1))
    cy.get('#s-1_1 .fold > summary').should('have.length', 1).and('have.text', 'The comments on this topic').click()
    cy.get('#s-1_1 .fold').should('have.attr', 'open')
    cy.get('#s-1_1 .fold .swarm svg circle.pt2').should('have.length', 5)
    cy.get('#s-1_1 .fold .lg').should('be.visible').and('contain.text', 'in the collective statement').and('not.contain.text', 'important to more')
    // Every comment's dot is one size.
    cy.get('#s-1_1 .fold .swarm svg circle.pt2:not(.few)').then((dots) => expect(new Set([...dots].map((d) => d.getAttribute('r'))).size).to.equal(1))
    cy.get('#s-1_1 [data-dot="1"]').click({ force: true })
    cy.get('.ev[data-open="1"]').should('contain.text', 'It is in the collective statement.')
    cy.viewport(390, 844)
    cy.window().should((win) => expect(win.document.documentElement.scrollWidth).to.be.at.most(win.innerWidth))
    expectQuiet()
    cy.contains('.crumb a', 'The report').click()
    cy.location('pathname').should('equal', PAGE)
    drawn()
    cy.visit(`${PAGE}#s-1_1`)
    drawn()
    cy.focused().should('have.class', 'sr-h').closest('.sr').should('have.id', 't-1_1')
  })

  it('has a page for each statement and one on how it was generated', () => {
    withFixture('three-groups.report')
    cy.visit(STATEMENTS)
    drawn()
    cy.get('#s-1_1 h3 a').click()
    cy.location('pathname').should('equal', `${PAGE}/statement/1_1`)
    drawn()
    cy.get('h1').should('have.text', 'The river and its banks')
    cy.get('.trace .tr').should('have.length', 3)
    // The same card as on the report: under the statement, closed at first.
    cy.get('.one .card .from > details.fold').should('not.have.attr', 'open')
    cy.get('.one .card .from > details.fold > summary').should('have.text', 'The comments on this topic')
    // Its own page is shared, so its card keeps its whole footer.
    cy.get('.one .card footer p').should('have.length', 3)
    cy.get('.one .card footer').should('contain.text', 'run on').and('contain.text', 'people,').find('a.by').should('have.length', 1)
    cy.contains('a', 'How was this generated?').click()
    cy.location('pathname').should('equal', `${PAGE}/how`)
    drawn()
    cy.get('.steps2 > li').should('have.length', 9)
    // The last two steps have no heading; the title has only the report's name under it.
    cy.get('.steps2 > li h2').should('have.length', 7)
    cy.get('.how .top .desc').should('have.length', 1)
    cy.contains('a', 'All collective statements').click()
    cy.location('pathname').should('equal', STATEMENTS)
  })

  it('with numbers only, at the width of a phone: the topics and their numbers, and no text', () => {
    cy.viewport(390, 844)
    withFixture('biodiversity.report')
    cy.visit(PAGE)
    drawn()
    cy.get('.trs .sr').should('have.length', 13)
    // Above ten topics the contents list the first ten under "Every topic", then "Show 10 more" and "Show all".
    cy.get('#contents').contains('a', 'Every topic').find('small').should('have.text', '13')
    cy.get('#contents .sub a:visible').should('have.length', 10)
    cy.get('#contents .toc-more button').then((b) => expect([...b].map((x) => x.textContent)).to.deep.equal(['Show 10 more', 'Show all']))
    cy.get('#contents .toc-more').then((el) => expect(el[0].scrollWidth).to.be.at.most(el[0].clientWidth))
    cy.contains('#contents .toc-more button', 'Show 10 more').click()
    cy.get('#contents .sub a:visible').should('have.length', 13)
    cy.get('#contents .toc-more').should('not.be.visible')
    cy.get('.card, [data-share], [data-order], [data-scatter]').should('not.exist')
    cy.get('.sr-b').first().should('be.visible').find('.swarm circle').should('have.length.greaterThan', 10)
    // Every comment in an open topic is closed at first, under its one control.
    // Two of the first ten topics have too few comments for a chart, and so no list of every comment.
    cy.get('.sr-b details.every').should('have.length', 8).and('not.have.attr', 'open')
    cy.get('.sr-b details.every').first().find('> summary').should('contain.text', 'Every comment in this topic').click()
    cy.get('.sr-b details.every').first().should('have.attr', 'open')
    cy.get('.sr-b details.every').first().find('ol li').should('have.length.greaterThan', 0)
    // Ten topics are shown at first; "Next 10" under them shows the rest, and then is gone.
    cy.get('.trs .sr:visible').should('have.length', 10)
    cy.get('#table > .trs + .topics-next button').should('have.length', 1).and('have.text', 'Next 10').click()
    cy.get('.trs .sr:visible').should('have.length', 13)
    cy.get('.sr-b details.every').should('have.length', 11)
    cy.get('.topics-next').should('not.be.visible')
    // No number before a topic; its name leads, and the boxes stay inside the page.
    cy.get('.trs .rk').should('not.exist')
    cy.get('.trs .sr .sr-h > :first-child').first().should('have.class', 'nm').and('have.css', 'font-size', '20px')
    // Nobody could say important in this conversation: the legend has the mini charts' marks and no importance bar.
    cy.get('#table .bar2 .tl .lg.ls').should('contain.text', 'inclusion threshold').and('not.contain.text', 'share of votes that said important')
    // Against "Topics" the buttons for every text, and beside the first topic its two; all of them inside the page.
    cy.get('#table > .tt > .gen-all > .gen').should('have.length', 2).each((b) => expect(b.find('.tk').text()).to.match(/^[0-9,]+ tokens in[0-9,]+ tokens out$/))
    cy.get('.trs .sr').first().find('> .c-l > .gen').should('have.length', 2)
    cy.get('.gen').each((b) => expect(b[0].getBoundingClientRect().right).to.be.at.most(390))
    cy.window().should((win) => expect(win.document.documentElement.scrollWidth).to.be.at.most(win.innerWidth))
    // Once the contents have scrolled away, a bar is locked to the top: Top, Section and Sort.
    // The clicks above scrolled down to "Next 10"; at the top of the page there is no bar.
    cy.scrollTo('top')
    cy.get('.pbar').should('not.be.visible')
    cy.get('#table').scrollIntoView()
    cy.get('.pbar').should('be.visible').and('have.css', 'position', 'fixed')
    cy.get('.pbar select').select('Most comments')
    cy.get('[data-sort="comments"]').should('have.attr', 'aria-pressed', 'true')
    // A new order shows its first ten.
    cy.get('.trs .sr:visible').should('have.length', 10)
    cy.get('.topics-next').should('be.visible')
    cy.window().should((win) => expect(win.document.getElementById('table').getBoundingClientRect().top).to.be.within(0, 80))
    cy.get('.trs .sr').eq(1).scrollIntoView()
    cy.window().then((win) => win.scrollBy(0, 20))
    cy.get('.pbar [data-to="section"]').click()
    cy.window().should((win) => expect(win.document.querySelectorAll('.trs .sr')[1].getBoundingClientRect().top).to.be.within(40, 80))
    cy.get('.pbar [data-to="top"]').click()
    cy.window().its('scrollY').should('equal', 0)
    cy.get('.pbar').should('not.be.visible')
    expectQuiet()
  })

  it('at the width of a phone, a comment opened in a statement and a long word do not widen the page; Back undoes going to a topic', () => {
    cy.viewport(390, 844)
    cy.readFile(`${FIXTURES}/three-groups.report.json`).then((doc) => {
      doc.comments.find((c) => c.id === 4).text = `https://localhost/${'a'.repeat(160)}`
      answerWith({ statusCode: 200, body: doc })
    })
    cy.visit(PAGE)
    drawn()
    cy.get('#t-1_1 .statement .ev-b').each((button) => {
      cy.wrap(button).click()
      cy.get('#t-1_1 .statement .ev').should('have.length', 1)
      cy.window().should((win) => expect(win.document.documentElement.scrollWidth).to.be.at.most(win.innerWidth))
    })
    cy.window().should((win) => expect(win.document.documentElement.scrollWidth).to.be.at.most(win.innerWidth))
    cy.get('[data-scatter] circle[data-go="0_0"]').click({ force: true })
    cy.location('hash').should('equal', '#t-0_0')
    cy.get('#t-0_0 .sr-b').should('be.visible')
    cy.focused().should('have.class', 'sr-h')
    cy.go('back')
    cy.location('hash').should('equal', '')
    expectQuiet()
  })

  it('with 500 topics: ten shown, ten more at each "Next 10", and the first ten of a new order', () => {
    cy.readFile(`${FIXTURES}/biodiversity.report.json`).then((doc) => answerWith({ statusCode: 200, body: repeated(doc, 500) }))
    cy.visit(PAGE)
    drawn()
    cy.get('.trs > .sr').should('have.length', 500)
    cy.get('.trs > .sr:visible').should('have.length', 10)
    cy.get('.trs > .sr:visible .sr-b .in').should('have.length', 10)
    cy.get('.trs > .sr[hidden] .sr-b .in').should('not.exist')
    cy.get('.trs > .sr:visible .sr-h .swarm.mini svg').should('have.length', 10)
    // The contents: ten names at first, ten more at "Show 10 more", every one at "Show all".
    cy.get('#contents .sub a:visible').should('have.length', 10)
    cy.contains('#contents .toc-more button', 'Show 10 more').click()
    cy.get('#contents .sub a:visible').should('have.length', 20)
    cy.get('.trs > .sr:visible').should('have.length', 10)
    cy.contains('#contents .toc-more button', 'Show all').click()
    cy.get('#contents .sub a:visible').should('have.length', 500)
    cy.get('#contents .toc-more').should('not.be.visible')
    cy.get('#table > .trs + .topics-next button').should('have.length', 1).and('have.text', 'Next 10').click()
    cy.get('.trs > .sr:visible').should('have.length', 20)
    cy.get('.trs > .sr:visible .sr-b .in').should('have.length', 20)
    cy.get('.trs > .sr:visible .sr-h .swarm.mini svg').should('have.length', 20)
    cy.get('.topics-next button').click()
    cy.get('.trs > .sr:visible').should('have.length', 30)
    cy.contains('[data-sort]', 'Most comments').click()
    cy.get('.trs > .sr:visible').should('have.length', 10)
    cy.get('.trs > .sr').then((rows) => expect([...rows].filter((r) => !r.hidden)).to.deep.equal([...rows].slice(0, 10)))
    cy.get('.topics-next').should('be.visible')
    expectQuiet()
  })

  it('a topic beyond those shown is shown when the contents or the plot go to it', () => {
    cy.readFile(`${FIXTURES}/three-groups.report.json`).then((doc) => {
      const d = repeated(doc, 16)
      // The topics with a narrative report last, beyond the first ten: in the document's order, and, with no
      // collective statement and the least share said important, in the order the page puts them in at first.
      // Their share stays a number, so that the plot draws them.
      d.topics.sort((a, b) => Boolean(a.narrative) - Boolean(b.narrative))
      d.topics.filter((t) => t.narrative).forEach((t) => {
        t.statement = null
        t.importance = 0
      })
      answerWith({ statusCode: 200, body: d })
    })
    cy.visit(PAGE)
    drawn()
    cy.get('.trs > .sr:visible').should('have.length', 10)
    cy.get('#t-1_1').should('not.be.visible')
    cy.contains('#contents a', 'Narrative reports').should('have.attr', 'href', '#t-1_1').click()
    cy.location('hash').should('equal', '#t-1_1')
    cy.get('#t-1_1 .sr-b').should('be.visible').and('contain.text', 'Clean, and green')
    cy.get('.trs > .sr:visible').should('have.length', 11)
    cy.get('#t-1_3001').should('not.be.visible')
    cy.get('[data-scatter] circle[data-go="1_3001"]').click({ force: true })
    cy.location('hash').should('equal', '#t-1_3001')
    cy.get('#t-1_3001 .sr-b').should('be.visible').and('contain.text', 'Clean, and green')
    cy.focused().should('have.class', 'sr-h')
    // "Next 10" shows the next of those still hidden: here the last four.
    cy.get('.topics-next button').click()
    cy.get('.trs > .sr:visible').should('have.length', 16)
    cy.get('.topics-next').should('not.be.visible')
    expectQuiet()
  })

  it('keeps every unclustered comment through sorting, opening and resizing', () => {
    withFixture('biodiversity.report')
    cy.visit(`${PAGE}/unclustered_comments`)
    drawn()
    cy.get('h1').should('contain.text', '29 of 154')
    cy.get('[data-dot]').should('have.length', 29)
    cy.get('[data-row]').should('have.length', 29)
    cy.get('[data-comments="divided"]').click()
    cy.get('[data-comments="divided"]').should('have.attr', 'aria-pressed', 'true')
    cy.get('select').select('distinct-0')
    cy.get('[data-row]').first().click()
    cy.get('[data-row]').first().should('have.attr', 'aria-expanded', 'true')
    cy.get('ol .ev .fan').should('have.length', 3)
    cy.get('[data-dot][tabindex="0"]').focus()
    cy.focused().trigger('keydown', { key: 'ArrowRight' })
    cy.focused().trigger('keydown', { key: 'Enter' })
    cy.get('ol .ev').should('not.exist')
    cy.get('figure .ev').should('be.visible')
    cy.viewport(390, 844)
    // A desktop scrollbar can take part of the emulated phone's viewport.
    // Check the chart was redrawn at its available width, including its coordinates.
    cy.get('figure .swarm svg').should(([svg]) => {
      const width = svg.parentElement.clientWidth
      expect(width).to.be.greaterThan(0).and.lessThan(390)
      expect(svg.clientWidth).to.equal(width)
      expect(svg.viewBox.baseVal.width).to.equal(width)
    })
    cy.get('[data-dot][aria-expanded="true"]').should('have.length', 1)
    cy.get('[data-comments="agreed"]').click()
    cy.get('.ev').should('not.exist')
    cy.get('[data-row]').should('have.length', 29)
    cy.get('header a').should('have.attr', 'href', PAGE)
    expectQuiet()
  })

  it('shows the importance count in violet and the denominator in ink', () => {
    cy.viewport(375, 812)
    cy.readFile(`${FIXTURES}/three-groups.report.json`).then((doc) => {
      doc.topics = []
      answerWith({ statusCode: 200, body: doc })
    })
    cy.visit(`${PAGE}/unclustered_comments/`)
    drawn()
    cy.get('[data-row="0"] .im').should('have.text', '30 of 157').and('have.css', 'color', 'rgb(21, 24, 29)')
    cy.get('[data-row="0"] .im b').should('have.text', '30').and('have.css', 'color', 'rgb(109, 40, 217)')
    cy.get('[data-row="0"]').click()
    cy.get('ol .ev .fan').should('have.length', 4)
    expectQuiet()
  })

  it('with the route switched off (Node answers 404), says quietly that there is no report yet', () => {
    cy.visit(PAGE)
    cy.contains('[role=status]', 'No topic report is stored for this conversation yet.', { timeout: 20000 })
    cy.get('h1').should('not.exist')
  })

  it('says why when there is none to show', () => {
    answerWith({ statusCode: 503, headers: { 'Retry-After': '1' }, body: { status: 'error', message: 'polis_err_topic_report_busy' } })
    cy.visit(PAGE)
    cy.contains('[role=status]', 'Too many requests for the topic report just now.', { timeout: 20000 })
    cy.then(() => expect(asked, 'asked three times in all, then no more').to.have.length(3))
  })
})
