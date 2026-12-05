import { denseFixture } from '../../../../client-topic-report/test/blocs-dense.fixture.mjs'

const PAGE = '/blocs_preview/r2blocsfixture'
const ROUTE = '**/api/v3/delphi/blocs*'
const FIXTURE = '../client-topic-report/test/blocs.fixture.json'

describe('Blocs preview page', () => {
  let external

  beforeEach(() => {
    external = []
    cy.intercept({ url: /^(?!https?:\/\/(?:localhost|127\.0\.0\.1)(?::\d+)?\/)[a-z]+:\/\// }, req => {
      external.push(req.url)
      req.destroy()
    })
    cy.intercept('POST', '**/api/v3/clientErrors*', { statusCode: 204, body: '' })
  })
  function answerWith(mutate = d => d) {
    cy.readFile(FIXTURE).then(doc => {
      cy.intercept('GET', ROUTE, { statusCode: 200, body: mutate(doc) }).as('blocs')
    })
  }

  it('shows named votes, orientation, sample counts and a keyboard control at 390 px', () => {
    cy.viewport(390, 844)
    answerWith()
    cy.visit(PAGE)
    cy.wait('@blocs').its('request.headers').should('not.have.property', 'authorization')
    cy.get('h1').should('have.text', 'Sets of statements that reveal blocs.')
    cy.contains('4 of 300 eligible people drawn').should('be.visible')
    cy.get('.statement-row .statement').should('have.length', 3)
    cy.get('.strip .pass').should('exist')
    cy.get('.strip .missing').should('exist')
    cy.get('.strip').each(strip => expect(strip[0].getBoundingClientRect().height).to.equal(48))
    cy.contains('For this bloc: disagree').should('be.visible')
    cy.get('#bloc-choice').focus()
    cy.get('#bloc-choice').should('have.focus').select('0')
    cy.get('.where circle.consistent_for').should('have.length', 1)
    cy.window().should(win => {
      expect(win.document.documentElement.scrollWidth).to.be.at.most(win.innerWidth)
      for (const el of win.document.querySelectorAll('p, label, figcaption, span, select')) {
        expect(parseFloat(win.getComputedStyle(el).fontSize)).to.be.at.least(13)
      }
    })
    cy.screenshot("blocs-phone")
    cy.viewport(1280, 900)
    cy.screenshot("blocs-desktop")
    cy.reload()
    cy.get('h1').should('be.visible')
    cy.then(() => expect(external.filter(url => !url.includes('queue.simpleanalyticscdn.com'))).to.deep.equal([]))
  })

  for (const width of [1280, 390]) {

    it(`keeps dense votes readable and aligned inside a bounded scroll area at ${width} px`, () => {
      cy.viewport(width, 900)
      answerWith(denseFixture)
      cy.visit(PAGE)
      cy.wait('@blocs')
      cy.get('.strip > span').should('have.length', 4800)
      cy.window().should(win => {
        const doc = win.document
        expect(win.innerWidth).to.equal(width)
        // A non-overlay vertical scrollbar occupies part of the viewport.
        // The document must fit the remaining width without horizontal overflow.
        expect(doc.documentElement.scrollWidth).to.equal(doc.documentElement.clientWidth)
        const region = doc.querySelector('.aligned.dense')
        expect(region.scrollWidth).to.be.greaterThan(region.clientWidth)
        for (const mark of doc.querySelectorAll('.strip > span')) {
          expect(mark.getBoundingClientRect().width).to.be.at.least(8)
        }
        for (const kind of ['pass', 'missing']) {
          const mark = doc.querySelector(`.strip .${kind}`)
          expect(parseFloat(win.getComputedStyle(mark, '::after').width)).to.equal(6)
        }
        const strips = [...doc.querySelectorAll('.strip')]
        for (const group of [0, 1]) {
          const columns = [0, 2, 4].map(row => strips[row + group])
          for (const index of [0, 399, 799]) {
            const lefts = columns.map(strip => strip.children[index].getBoundingClientRect().left)
            expect(lefts[0]).to.equal(lefts[1])
            expect(lefts[0]).to.equal(lefts[2])
          }
        }
      })
      cy.get('.aligned').focus()
      cy.get('.aligned').should('have.focus').scrollTo('right')
      cy.window().should(win => {
        const region = win.document.querySelector('.aligned')
        expect(region.scrollLeft).to.be.greaterThan(0)
        const strips = [...region.querySelectorAll('.strip')]
        const mark = strips.at(-1).lastElementChild.getBoundingClientRect()
        expect(mark.right).to.be.at.most(region.getBoundingClientRect().right + 1)
        const heading = region.querySelectorAll('.group-heading')[1].getBoundingClientRect()
        expect(heading.left).to.be.at.least(region.getBoundingClientRect().left + 160)
        expect(heading.right).to.be.at.most(region.getBoundingClientRect().right + 1)
        const label = region.querySelector('.statement').getBoundingClientRect()
        expect(label.left).to.equal(region.getBoundingClientRect().left)
      })
      cy.get('.intro-maps .group-label').should('have.length', 6)
      cy.get('.where .group-label').should('have.length', 2)
      cy.get('.statement-map').should('have.length', 2)
      cy.get('.statement-map circle.agree').should('exist')
      cy.get('.statement-map circle.pass').should('exist')
      cy.get('.statement-map path.missing').should('exist')
      cy.get('.aligned').scrollTo('left')
      cy.screenshot(`blocs-dense-${width}`)
    })
  }

  it('escapes text, reports withheld sets and preserves unknown freshness', () => {
    answerWith(doc => {
      doc.sets = []; doc.withheld_sets = 1; doc.introductory_statements = [null, null]
      doc.drawing = []; doc.statements[0].text = '<script>throw new Error("unsafe")</script>'
      return doc
    })
    cy.visit(PAGE)
    cy.contains('1 sets withheld').should('be.visible')
    cy.contains('Freshness unknown').should('be.visible')
    cy.contains('No drawable map').should('be.visible')
    cy.get('#bloc-choice').should('not.exist')
  })
  for (const [statusCode, body, words] of [
    [200, { reason: 'not_stored' }, 'No blocs analysis is stored'],
    [404, { message: 'polis_err_blocs_version_not_found' }, 'This saved capture is not available'],
    [422, {}, 'too large to send'],
    [500, {}, 'could not be read'],
    [503, {}, 'preview is busy']
  ]) {

    it(`shows the ${statusCode} response`, () => {
      cy.intercept('GET', ROUTE, { statusCode, body })
      cy.visit(PAGE)
      cy.contains('[role=status]', words, { timeout: 15000 }).should('be.visible')
    })
  }
})
